# 15. Qualify the first releases

**Depends on** the steps for each artifact being shipped. The Rust Format
API can be previewed after [03](03-writer.md). The local Application API and CLI
can be previewed after [04](04-local-cli.md). Qualify the personal S3
workflow after [11](11-onboarding.md). The UI and language packages can
ship independently when their own checks pass.

**Outcome.** A user can install a release and demonstrate recovery of their
data. A library author can identify the exact format revision it implements.

## Work

- [ ] Build a small downstream Rust consumer against each public library.
  Test the format crate alone, local application features, and enabled
  cloud and job features. Run the native bindings with no `gaga` binary
  available. Verify the CLI and desktop depend only on public operations.
- [ ] Document an operation matrix for Rust, CLI, desktop, Python, Node.js,
  and browser releases. For each shipped command, link the corresponding
  public Rust operation and test its successful result and error mapping.
  Record runtime-specific limits and optional adapters.
- [ ] Run the [shared vectors](../tests/vectors/manifest.json) and cross-read
  outputs between available writers and readers. Include malformed inputs,
  Unicode collisions, large offsets, and extraction safety. Preserve fixtures
  for every released format revision.
- [ ] Exercise a full personal archive cycle with a generated large tree,
  a single large file, and mixed codecs. Record peak RAM, scratch usage,
  request counts, bytes retransmitted, and restored content digests.
  Repeat with injected disconnects and process termination.
- [ ] Run a small, explicitly configured AWS integration test before claiming
  Deep Archive support. Verify actual object classes, offline index use,
  asynchronous restoration, session renewal, and a final byte comparison.
  Document cost and cleanup ownership. Keep the default CI suite local.
- [ ] Package the applicable binaries and libraries. Provide checksums,
  installation and upgrade instructions, and a compatibility matrix for
  binary format, Rust APIs, CLI, job database, and binding versions. Track
  API compatibility separately from the on-disk format version.
- [ ] Review the draft specification against observed behavior. Record
  unresolved limits, migration paths, and support for interrupted jobs
  across upgrades. Decide separately when to declare format v1 stable.

## Acceptance

From a clean installation, a tester follows the published guide, verifies
a recovered tree against the original, and rebuilds the catalog from the
indexes. Publish the test conditions and distinguish simulated scale from
live cloud results. A release does not claim an untested recovery path.
