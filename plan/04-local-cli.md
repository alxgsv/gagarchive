# 04. Build the local Application API and Rust CLI

**Depends on** [02](02-reader.md) and [03](03-writer.md). **Outcome.** A
user can complete a local archive and recovery cycle without cloud setup.

## Application API

- [ ] Implement public `pack`, `index`, `list`, `verify`, and `extract`
  operations in `gaga-app`. Accept typed options, including explicit
  destinations and resource limits. Return structured results. Support
  individual paths, a subtree, and the whole archive.
- [ ] Walk the source tree, report omissions, include empty directories,
  and exclude outputs and job files. Build a disk-backed inventory sorted
  by path bytes with sizes, modes, timestamps, and source identities.
  Submit ordered entries to the [Format API](03-writer.md).
- [ ] Check each source at open and after reading. Report changes and
  document when a filesystem snapshot is necessary. For automatic
  compression, sample a bounded prefix, replay those bytes into the writer,
  and record the chosen settings for [resumption](08-resumability.md).
- [ ] Write to an incomplete file on the destination filesystem. Flush and
  publish complete output without silently replacing existing files.
  Regenerate a missing `.ggi` from a verified embedded index without
  decompressing payloads.
- [ ] Implement safe extraction per [§9](../docs/format-v1.md#9-security-considerations).
  Constrain writes to the target directory, account for links and name
  collisions, verify content before publication, and preserve supported
  permissions and modification times.
- [ ] Expose progress events and an explicit cancellation request. Keep
  file traversal, buffering, and extraction in Rust so other clients can
  run a whole operation in one call.

## CLI client

- [ ] Use `clap` in `gaga-cli` to map the [README commands](../README.md#proposed-cli)
  and `gaga verify` to public operations. Translate interactive answers
  into typed inputs. Keep defaults and path selection rules in `gaga-app`.
- [ ] Keep machine-readable output on stdout and progress on stderr. Map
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
