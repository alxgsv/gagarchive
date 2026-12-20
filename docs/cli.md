# Command line

`gaga` packs, lists, checks and extracts archives. This guide covers local
files, archives behind an HTTP(S) URL and scripting. See the
[Amazon S3 guide](s3.md) for commands that take `s3://` locations.
Local file operations need macOS, Linux or another Unix.

- [Local CLI](#local-cli) and [file names](#archive-and-index)
- [Selecting entries](#selecting-entries) with paths and globs
- [Packing](#packing) and [resuming a local job](#resume-local-packing)
- [Job states](#resumable-job-states)
- [Reading and recovery](#reading-and-recovery)
- [Reading over HTTP](#reading-over-http)
- [Automation](#automation), including exit codes

## Local CLI

[Install a release](release.md#install-with-the-script), or build from the
repository root with Rust 1.94.1+ and a C toolchain.

```sh
cargo install --locked --path crates/gaga-cli
gaga --help
```

For a directory containing `photos/2024/birthday.jpg`, try this round trip.

```sh
gaga pack ./photos -o photos.gga
gaga index photos.gga
gaga ls photos.ggi
gaga verify photos.gga
gaga extract photos.gga 2024/birthday.jpg -o ./restored
```

The recovered file is `restored/2024/birthday.jpg`. Extraction preserves
paths relative to the archive root. The default destination is the current
directory.

## Archive and index

| File | Purpose |
| --- | --- |
| `photos.gga` | Self-contained archive with file data and an embedded index. |
| `photos.ggi` | Optional copy of the index for browsing while the archive is offline. |

One index describes exactly one archive. To keep the pair together, place
both files in the same directory with the same base name. For example,
`photos.2024.gga` pairs with `photos.2024.ggi`. For a local archive whose
name does not end in `.gga`, the application appends `.ggi` to the whole
name, so `backup.2024.12` pairs with `backup.2024.12.ggi`.

Use `gaga objects --indexes-only` on an S3 prefix to discover its indexes,
then run `gaga ls` with a glob on each candidate `.ggi`. An optional local
catalog for repeated searches across archives is planned and can be built
from the same indexes. [Catalog plan](../plan/10-catalog.md)

## Selecting entries

`ls` and `extract` take the same paths and glob patterns. Quote patterns so
your shell passes them to Gaga without expanding local files. Preview the
selection on a detached index, then use it on the archive.

```sh
gaga ls photos.ggi '2024/**/*.jpg' '2025/cover.jpg'
gaga extract photos.gga '2024/**/*.jpg' '2025/cover.jpg' -o ./restored
gaga extract photos.gga 2024 2025 README.txt -o ./another-copy
```

| Selector | Matches |
| --- | --- |
| No selector | Every entry |
| `2024` | The named directory and its entire subtree |
| `2024/*` | Immediate children, including subdirectory entries |
| `2024/**` | All descendants at every depth |
| `2024/**/*.jpg` | JPEG names ending in `.jpg` directly in `2024` or below it |
| `img?.png` | One Unicode character between `img` and `.png` |
| `202[3-5]/[ab]*` | Direct children beginning with `a` or `b` in those years |
| `[!0-9]*` | Root names starting with a character outside the digit range |

`*`, `?` and character classes never cross `/`. Use `**` as a whole path
component. A directory matched by a wildcard selects just that entry.
Matching is case-sensitive, includes dotfiles and preserves Unicode spelling.
Within brackets, put a literal hyphen first or last, or escape it as
`\-`. Use separate ranges such as `[a-z0-9]`. Ambiguous ranges such as
`[a-b-c]` are rejected.
To address names containing metacharacters, pass `--literal` for the whole
selection or escape individual characters with a backslash.

```sh
gaga ls photos.ggi --literal 'photos/[2024]/image.jpg'
gaga extract photos.gga 'photos/\[2024\]/image.jpg' -o ./restored
```

Overlapping matches appear once in archive order. Each exact path must
exist. Globs may match nothing individually. If the combined selection
matches nothing, the command exits with code 3. Exact files use direct
index lookups. Broad patterns can scan the entire index. Only extraction
reads selected payloads, and `--max-bytes` applies across all selected files.

## Packing

- A single file keeps its base name. A directory contributes its contents,
  including empty directories. Links, special files and names that cannot
  be represented in v1 cause an error. Use a filesystem snapshot for a
  consistent backup of a live tree. The packer checks file identity, size
  and timestamps when reading each entry, but files may change afterwards.
- The default `--compression auto` samples up to 64 KiB per file. It uses
  Zstandard level 3 if the sample shrinks by at least 5%. Select
  `--compression store` or `--compression zstd` to override this choice.
  Empty files always use Store.
- Budget space next to the output for the staged archive, a temporary
  SQLite inventory and index buffers on disk. `--max-inventory-bytes` caps
  the database file alone. Use `--resumable` to keep progress on interruption.
- Use `pack --index` to create both files in one pass. The archive is
  published first and remains usable if publishing the index fails.

## Resume local packing

**Experimental.** Start a local job with `--resumable`. The initial scan
must finish before the CLI prints the job ID to stderr. Once you have the
ID, use Ctrl+C to stop, or request a pause from another terminal.

```sh
gaga pack ./photos -o photos.gga --index --resumable --progress
gaga jobs --json
gaga pause <job-id>
gaga resume <job-id> --progress
```

Keep the private jobs directory outside the input tree. The default is
`$HOME/.local/state/gaga/jobs`. Set `GAGA_JOBS_DIR` or pass the same
`--jobs-dir` on every invocation to change it. Local jobs work without
AWS support. Leave the journal, inventory and index scratch space on a
filesystem supporting locks. The partial archive and optional index live
in a private directory beside the destination, which must support hard
links. Keep both locations available until the job finishes.

- The scan freezes the paths. Later additions are ignored. Completed
  entries survive removal of their originals. Missing or changed pending
  files stop the job. Use a snapshot for a consistent point-in-time backup.
- Each entry and roughly every 4 MiB of new payload output within a file
  trigger a sync and a journal update. This adds overhead for small files.
  Restarting verifies the saved output and discards any uncommitted tail.
  The interrupted file is read again from its start. The worker compares
  regenerated bytes before appending and requires the recorded Zstandard
  version for `auto` or `zstd`.
- Before publication the worker verifies the entire staged archive and
  optional index. If the archive was published first and the index failed,
  resolve any destination conflict and resume to publish the missing index.
  The worker never overwrites an existing file. Use `gaga cancel <job-id>`
  to discard an idle, unpublished job. Terminal jobs remain in `jobs`.

## Resumable job states

Local packing, direct S3 packing and uploads share the same
[job controls](../crates/gaga-app/src/job.rs). Run `gaga jobs --json` to see
the phase, whether a worker is running and whether a pause is pending.
Only one worker can resume or cancel a job at a time.

| Phase | What you can do |
| --- | --- |
| `writing` | Resume from the last checkpoint or cancel an idle job. |
| `staging` (S3) | Resume the sealed archive and stage its index, or cancel before completion starts. |
| `completing` (S3) | Resume to check whether S3 accepted the archive. A confirmed conflict on the first attempt can return the job to `staging`. |
| `publishing` | Resume publication of the archive and index. Local cancellation is still possible if the staged archive has no other hard links. |
| `cleanup` | Resume to finish cleaning up after publication. |
| `completed` | Repeating resume or cancel leaves the published files intact. |
| `cancelling` | Retry cancel to finish cleanup. Resume is blocked. |
| `cancelled` | Repeating cancel is safe. Start a new job to archive the files. |

A pause request is safe to repeat. The worker checks for it while writing
locally and through index publication on S3. The next resume clears it.
A progress callback can stop forwarding events without affecting the job.
To stop work, use the cancellation token or `pause`. To discard the job,
wait for the worker to stop and use `cancel`. If cleanup fails, restore
access to the workspace or bucket and repeat `gaga cancel <job-id>`.

If the disk fills up, free space without deleting job files and run
`gaga resume <job-id>`. The worker checks the saved data before reusing it.

## Reading and recovery

- `gaga ls photos.ggi` works with the archive offline. With a `.gga` input,
  `ls`, `verify` and `extract` check a sibling `.ggi` if present. A mismatch
  fails the operation. Use `--embedded-only` to ignore the sibling explicitly.
- `index` validates the embedded index and copies it without decoding file
  data. `verify` also checks every payload and compares the complete sibling
  index when present.
- Commands refuse to overwrite existing files. Extract into a private
  directory on a filesystem supporting hard links. Existing parents of a
  selected entry can be reused. A selected directory must be new.
  Files appear at their final paths only after verification. An interruption
  can leave earlier files and directories in place. Extraction restores
  permission bits and modification times where available.

## Reading over HTTP

The default CLI accepts an HTTP(S) URL wherever `ls`, `extract`, `verify`
or `index` expects an archive. These examples use shell variables for the two URLs.

```sh
# Browse the index while the archive is offline.
gaga ls "$INDEX_URL" 2024

# Read the embedded index and retrieve one file.
gaga extract "$ARCHIVE_URL" 2024/birthday.jpg -o ./restored

# Use an explicit external index and check the pairing before extraction.
gaga extract "$ARCHIVE_URL" 2024/birthday.jpg --index-url "$INDEX_URL" -o ./other

# Save a local copy of the embedded index.
gaga index "$ARCHIVE_URL" -o ./photos.ggi
```

The CLI never guesses a sibling URL. Use the final object URL because
redirects are disabled. A full `verify` reads all file data and can incur
substantial transfer costs. Prefer HTTPS. Signed URLs can be visible in
shell history or process arguments even when omitted from diagnostics.

The server must return `206 Partial Content` with an exact `Content-Range`,
an identity representation and a strong ETag. The first request asks for
the last 64 bytes. Later requests send `If-Match`. A version change
invalidates the source and returns exit code 8. Reopen it to read the
new version. An HTTP 404 is a transport error (1). A missing path in
a readable archive returns 3.

## Automation

Use `--json` for JSON Lines on stdout and `--progress` for counters on
stderr. Check the exit status even after receiving listing rows.
`--max-entries` limits the entire archive. `--max-bytes` limits uncompressed
input for packing or decoded bytes for verification and extraction.
For `recover-index`, it caps the staged index size.

| Exit | Meaning |
| --- | --- |
| 0 | Success |
| 1 | I/O failure or unavailable input |
| 2 | Invalid arguments |
| 3 | Archive path or required recovery object absent |
| 4 | Invalid format or integrity failure |
| 5 | Unsupported feature or input |
| 6 | Resource limit |
| 7 | Destination already exists |
| 8 | Source changed |
| 9 | AWS credentials unavailable or rejected |
| 10 | AWS reported an expired session |
| 11 | AWS access denied |
| 12 | Missing AWS region |
| 13 | S3 object requires restoration |
| 130 | Cancelled with Ctrl+C |
