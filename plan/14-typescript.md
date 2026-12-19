# 14. Bind both APIs for Node.js and the reader for browsers

**Outcome.** A TypeScript caller can choose low-level archive operations or
a complete native workflow. A browser can browse remote archives and read
a single file without downloading the entire object.

**Delivery.** Follow the [post-release sequence](01-workspace.md#after-the-first-release).
Keep cross-archive search optional for consumers of the bindings.

## Format API

**Depends on** [02](02-reader.md) and [03](03-writer.md). Remote reads
also use the transport contract from [05](05-http.md).

- [ ] Bind `gaga-core` using napi-rs for Node.js. Provide typed async
  iteration, lookup, streaming reads, sequential writing, and validation.
  Accept buffers and streams with backpressure. Propagate final digest errors.
- [ ] Target the format reader through WebAssembly for browsers. Test codec
  compatibility early. Use Blob and Fetch adapters with the same lookup
  semantics as Node.js. Keep native dependencies out of the browser bundle.
- [ ] Preserve 64-bit values with `bigint` or an equivalent exact type.
  Check conversions at platform boundaries. Compare UTF-8 bytes and preserve
  U+FEFF. Keep display ordering independent of lookup order.
- [ ] Document CORS requirements, request cancellation, immutable URLs,
  and the handling of expired signed URLs. Do not embed AWS secrets in
  browser code.

## Application API for Node.js

**Depends on** [04](04-local-cli.md) for local operations. Add optional
features as [S3](07-direct-s3.md), [jobs](08-resumability.md),
[restore](09-restore.md), and [catalogs](10-catalog.md) become available.

- [ ] Share literal and glob selections between listing and extraction.
  Expose restore planning, explicit submission and status by S3 archive
  and version independently of selected paths and local jobs.

- [ ] Expose directory packing, index generation, listing, verification,
  safe extraction, upload, restoration, source search, and resumable jobs
  through `gaga-app`. Keep traversal, compression, retries, and scheduling
  in Rust. Return typed results and errors.
- [ ] Run long operations off the event loop. Batch progress notifications
  and expose explicit pause, resume, and cancel requests. Closing a listener
  must not discard a job.

## Acceptance

Run the [reader vectors](../tests/vectors/manifest.json) in Node.js and a
browser. Check Unicode order, the oversized index, and timestamp precision.
Verify a Node.js-produced archive in Rust. With no CLI installed, interrupt
and resume a simulated S3 upload while the event loop remains responsive.
A browser network trace shows bounded reads for a known path and safe
handling of HTTP 200. The browser build requires no local job database.
