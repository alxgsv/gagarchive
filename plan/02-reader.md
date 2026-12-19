# 02. Format API for reading archives and standalone indexes

**Depends on** [01](01-workspace.md). **Outcome.** A library caller can
browse a detached `.ggi` offline and read a verified file from a `.gga`.

## Work

- [ ] Expose public archive and index readers in `gaga-core`. Define a byte
  source with a stable length and exact range reads. Start with memory and
  a caller-supplied file handle. Support asynchronous adapters without
  requiring a specific runtime. Use checked 64-bit arithmetic.
- [ ] Follow [§§3–6](../docs/format-v1.md#3-binary-conventions-and-layout).
  Read the footer and index root, bound allocations, validate descriptors,
  and fetch only the candidate page for exact lookup. Distinguish archive
  offsets from index offsets.
- [ ] Expose listing, subtree iteration, exact lookup, streamed file reads,
  and full validation. Return typed entries and stream to a caller-selected
  sink. Content remains unverified until the stream finishes successfully.
  Preserve original UTF-8 bytes, including U+FEFF.
  Validate the entire selected page and check Store and Zstandard payloads.
- [ ] Support an embedded index, a standalone index, and a supplied pair.
  Check the complete header, length, UUID, and footers before extraction.
  Report an unchecked pairing when only the index is available.
- [ ] Bound decoded output and Zstandard windows. Surface final checksum
  errors to streaming callers. Full validation also checks parents and
  continuity across pages.

## Acceptance

- A standalone Rust example opens a byte slice, lists entries, and reads a
  file into a caller-owned buffer using only the Format API. No filesystem
  discovery or extraction policy is required.
- Execute every applicable [Appendix D](../docs/format-v1.md#appendix-d-binary-conformance-tests)
  case, including mismatched pairs, a bad record after the target, and the
  virtual oversized root. Assert the expected failure category.
- For a multi-page archive, tracing shows no unrelated payload or neighboring
  page read during exact lookup. An empty file requires no payload request.
- Listing `p` in the multipage fixture finds `p/x` and `p/y`, excludes `p-`,
  and crosses the page boundary. An offline listing never opens the archive.
