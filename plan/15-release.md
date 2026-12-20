# 15. Qualify the CLI and Rust libraries for the first release

**Depends on** the steps for each artifact being shipped. The Rust Format
API can be previewed after [03](03-writer.md). The local Application API and CLI
can be previewed after [04](04-local-cli.md). Qualify the personal S3
workflow after [11](11-onboarding.md). The UI and language packages can
ship independently when their own checks pass.

**Outcome.** A user can install a release and demonstrate recovery of their
data. A library author can identify the exact format revision it implements.

## First release

Ship `gaga`, `gaga-core` and `gaga-app` after steps 01–09 and 11.
Use explicit paths and S3 URIs throughout. Keep the desktop app, catalog,
Python, Ruby and TypeScript out of the first release criteria.

## Work

See the [0.1.0 release record](../docs/release.md) for the tested build,
compatibility, local measurements and the maintainer-run paid AWS check.

- [x] Build a small downstream Rust consumer against each public library.
  Test the format crate alone, local application features, and enabled
  cloud and job features. Verify the CLI depends only on public operations.
- [x] Document an operation matrix for Rust and the CLI. For each shipped
  command, link the public Rust operation and test its result and errors.
  Record runtime-specific limits and optional adapters.
- [x] Run the [shared vectors](../tests/vectors/manifest.json) and cross-read
  outputs between available writers and readers. Include malformed inputs,
  Unicode collisions, large offsets, and extraction safety. Preserve fixtures
  for every released format revision.
- [x] Exercise a full personal archive cycle with a generated large tree,
  a single large file, and mixed codecs. Record peak RAM, scratch usage,
  request counts, bytes retransmitted, and restored content digests.
  Repeat with injected disconnects and process termination.
- [x] Run a small, explicitly configured AWS integration test before claiming
  Deep Archive support. Verify actual object classes, offline index use,
  asynchronous restoration, session renewal, and a final byte comparison.
  Document cost and cleanup ownership. Keep the default CI suite local.
- [x] Package the applicable binaries and libraries. Provide checksums,
  installation and upgrade instructions, and a compatibility matrix for
  binary format, Rust APIs, CLI and job database. Track
  API compatibility separately from the on-disk format version.
- [x] Review the draft specification against observed behavior. Record
  unresolved limits, migration paths, and support for interrupted jobs
  across upgrades. Decide separately when to declare format v1 stable.

## Acceptance

From a clean installation, follow the published guide, discover a detached
index by prefix, browse it offline and verify a recovered tree against the
original. Repeat recovery with only the archive and its embedded index.
Publish the test conditions and distinguish simulated scale from live
cloud results. A release does not claim an untested recovery path.

## Later releases

- [ ] Run the [agent CLI scenarios](16-agent-cli.md#acceptance) without
  a terminal. Check compatibility with existing JSON Lines consumers.
- [ ] Verify the [desktop app](12-desktop.md) uses public APIs and runs
  without a CLI installation or catalog.
- [ ] When [cross-archive search](10-catalog.md) ships, delete and rebuild
  its catalog from the indexes without losing saved locations or jobs.
- [ ] Extend the operation and compatibility matrices for [Python](13-python.md),
  [Node.js and browsers](14-typescript.md) and [Ruby](17-ruby.md). Run native
  bindings without the `gaga` binary and test browser-specific limits.
