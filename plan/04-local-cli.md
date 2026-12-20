# 04. Build the local Application API and Rust CLI

**Depends on** [02](02-reader.md) and [03](03-writer.md). **Outcome.** A
user can complete a local archive and recovery cycle without cloud setup.

## Application API

- [x] Implement public `pack`, `index`, `list`, `verify`, and `extract`
  operations in `gaga-app`. Accept typed options, including explicit
  destinations and resource limits. Return structured results. Support
  individual paths, a subtree, and the whole archive. [Step 09](09-restore.md)
  adds reusable selections with multiple exact paths and globs.
- [x] Walk the source tree, report omissions, include empty directories,
  and exclude outputs and job files. Build a disk-backed inventory sorted
  by path bytes with sizes, modes, timestamps, and source identities.
  Submit ordered entries to the [Format API](03-writer.md).
- [x] Check each source at open and after reading. Report changes and
  document when a filesystem snapshot is necessary. For automatic
  compression, sample a bounded prefix, replay those bytes into the writer,
  and record the chosen settings for [resumption](08-resumability.md).
- [x] Write to an incomplete file on the destination filesystem. Flush and
  publish complete output without silently replacing existing files.
  Regenerate a missing `.ggi` from a verified embedded index without
  decompressing payloads.
- [x] Implement safe extraction per [§9](../docs/format-v1.md#9-security-considerations).
  Constrain writes to the target directory, account for links and name
  collisions, verify content before publication, and preserve supported
  permissions and modification times.
- [x] Expose progress events and an explicit cancellation request. Keep
  file traversal, buffering, and extraction in Rust so other clients can
  run a whole operation in one call.

## CLI client

- [x] Use `clap` in `gaga-cli` to map the [README commands](../docs/cli.md#local-cli)
  and `gaga verify` to public operations. Translate command arguments
  into typed inputs. Keep defaults and path selection rules in `gaga-app`.
- [x] Keep machine-readable output on stdout and progress on stderr. Map
  library errors to diagnostics and exit codes. Translate terminal signals
  to library requests without embedding job transitions in the CLI.

## Acceptance

First run the workflow from a Rust integration test with no terminal or
CLI process. Then run the commands below against the same fixture tree.
Disconnect the archive for the index listing and reconnect it for
verification and extraction.

```sh
gaga pack ./photos -o photos.gga
gaga index photos.gga
gaga ls photos.ggi
gaga verify photos.gga
gaga extract photos.gga 2024/birthday.jpg -o ./restored
```

Compare both clients' listings, recovered bytes, and error categories.
Test a shrinking input, disk exhaustion, and cancellation. Check that corrupt
data, a pre-existing destination, and a directory symlink pointing outside
the target cannot cause an overwrite. Run the complete workflow offline.

## Implementation notes

The [library tests](../crates/gaga-app/tests/local.rs) and
[CLI tests](../crates/gaga-cli/tests/local.rs) exercise the workflow on
Unix. Extraction uses directory handles and hard links for per-file
publication. The temporary SQLite inventory records codec decisions for
the current job. Durable checkpoints and restart are part of
[step 08](08-resumability.md).
