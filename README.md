<h1 align="center">
  <img src="docs/iceberg.svg" alt="" width="656"><br>
  Gagarchive
</h1>

Gagarchive is a proposed format for finding files in long-term storage
when you remember only part of a name or path. Store immutable `.gga`
archives in S3 Glacier Deep Archive and keep their optional `.ggi` indexes
in S3 Standard or on disk. Each index contains the original paths. Scan
the available indexes to find matching files and decide which archives
to restore while their data is still offline.

Once the archive is readable, you can retrieve a file by path over S3 or
HTTP without downloading the whole archive. Each file is stored as-is or
compressed independently with Zstandard.

The [version 1 format specification](docs/format-v1.md) is a draft.
The Rust [Format API](crates/gaga-core/src/lib.rs) can write archives, browse
detached indexes, stream individual files, and verify a complete archive.
The Rust [Application API](crates/gaga-app/src/lib.rs) and [gaga CLI](#local-cli)
support local archives on Unix and remote reads over
[HTTP(S)](#reading-over-http) and [Amazon S3](#reading-from-amazon-s3).
Experimental [direct S3 writes](#storing-archives-in-amazon-s3) are available.
Follow the [AWS setup guide](docs/aws-setup.md) to create a private bucket,
sign in and verify your first backup.
Python and Ruby programs can use both APIs through the bindings for
[Python](python/README.md) and [Ruby](ruby/README.md). So can Node.js, and a
browser can read single files out of a remote archive through the
[TypeScript packages](typescript/README.md).
See [CONTRIBUTING.md](CONTRIBUTING.md) for build instructions.

## Desktop preview

The [desktop app](desktop) is a native Rust client built with
[GPUI](https://github.com/zed-industries/gpui) and
[GPUI Kit](https://github.com/longbridge/gpui-kit). It calls the Application
API directly. On macOS with Xcode and Rust 1.100 or newer, run it from
the repository root.

```sh
cargo run --locked --manifest-path desktop/Cargo.toml
```

Drop a local file into the window or press **⌘O**. Try
[unicode.ggi](tests/vectors/unicode.ggi) to browse an index offline.
Open [unicode.gga](tests/vectors/unicode.gga) to check the sibling and
extract files. The window distinguishes an embedded index, a matched
pair and a standalone index. Matching checks the archive identity and
footer. File contents are verified during extraction.

Use **⌘N** or **New Archive…** to archive a folder or file. Choose the
source, review compression (**Auto**, **Store** or **Zstandard**), the
optional external `.ggi` index and **Resumable**, then choose a destination;
the app adds the `.gga` extension when it is missing, shows live entry and
byte progress, and opens the result when it finishes. Resumable creation
writes checkpoints to the shared job store, so pausing keeps the job in
**Jobs**. Dropping a folder also starts this flow. Use **⌘O** or **Open…**
to browse an existing local archive or index. In the creation panel switch
**Destination** to **S3 archive** to enter an explicit
`s3://bucket/key.gga` destination, optional AWS profile and region, and an
archive storage class (**Deep Archive** by default or **Standard**). The
sibling `.ggi` index is always published in Standard storage. Choose
**Review Estimate** to inspect both destinations, storage classes,
upper-bound archive and index sizes, part size, local scratch space and
staging prefix before starting; no S3 requests are sent while estimating.
**Start S3 Creation** streams the archive directly to S3, or creates a
resumable `UploadJobs` job in the shared **Jobs** panel when **Resumable**
is on. Standard archives open in the browser. Deep Archive creations open
their `.ggi` index for browsing and selection. Credentials stay in the native AWS
provider.

Use **⇧⌘O**, **Open S3…** or **File > Open S3 Location…** to open an
explicit `s3://bucket/key.gga` archive or `s3://bucket/key.ggi` detached
index. Optionally specify the object's version ID. Leave the AWS profile
and region blank to use
`AWS_PROFILE`, `AWS_REGION`, the shared AWS profile and the SDK provider
chain. Credentials stay in the native AWS SDK provider and are never stored
in the app or its settings. The app pins the selected S3 object version,
filters its paths like a local archive, and uses checked extraction that
rechecks identity and pairing. Opening an S3 location never requests a restore.

To recover files from **Deep Archive**, open a local or S3 `.ggi`, select
files or folders, then choose **Restore…** below the list. For a local
index, enter the matching S3 archive URI. For an S3 index, the app suggests
the sibling `.gga`. Use **Edit Location…** to specify an archive version
or switch to a profile with restore access. Without an index, enter the
`.gga` URI in **Open S3…** and choose **Restore…**.

Review the status, whole archive size and selection size. Choose **Bulk**
or **Standard** and how many days to keep the temporary copy. Only
**Request Restore** sends a restore request. AWS may charge for retrieving
the **whole archive** and storing the temporary copy. The selection controls
what you download once the archive is available.

Use **Refresh Status** to check progress. The app saves a private bookmark
under `~/.local/state/gaga/restores` before submitting a request and checks
S3 on launch. Bookmarks hold the URI, version, object identity, profile and
region references, and index identity and row numbers for a selection.
After reopening, choose **View Restores… → Check → Open Archive**. The app
checks the embedded index against your original selection. Extract the
selected files normally or choose **Show All Files**. **Forget** removes
the local bookmark. S3 manages the restore and temporary copy independently
of the **Jobs** panel.

Use **⌘J** or **Jobs…** to inspect local resumable packing jobs and S3
`upload` / `s3-pack` jobs from the shared CLI and desktop job store. The
panel lists each job's kind, phase, running/idle/paused state, confirmed
bytes and exact or estimated archive size. Pause running jobs, or resume or
cancel idle jobs. S3 resume and cancel use the native AWS SDK with the
job's saved profile and region hints; credentials stay in the native
provider. Ownership conflicts and missing multipart uploads report
actionable errors.

Use **⌘F** to filter by a substring of the full path, then **↓** or
**Enter** to focus the results. Use the arrow keys to select a file or
directory and **Page Up** or **Page Down** to change pages. Press
**Space** to check entries, **Shift+↑/↓** to extend a range,
**⌘-click** / **Ctrl-click** to toggle one row and **⌘A** / **Ctrl+A** to
select the current page. Press **Esc** in the list to clear a selection. The inspector shows totals for multiple selected entries.
Press **⌘I** to show or hide the inspector. Press **Enter** in the list
or **⇧⌘E** to choose a destination, even with the inspector hidden.
Press **Esc** to cancel an operation. Names such as `[a]*` are literal.
Extraction preserves relative paths and refuses to overwrite existing
files. After cancellation or failure, previously extracted files remain.

This preview keeps one listing in memory, up to 100,000 entries and
16 MiB of UTF-8 path names. Local browsing needs no catalog, CLI
installation or AWS credentials; S3 locations use the native AWS SDK and
your configured profile or environment. Use the [CLI](#local-cli) for
larger listings, globs, uploading existing local archives to S3 and direct
S3 packing options outside the app.

## Writing an archive in Rust

Run the [writer example](crates/gaga-core/examples/write.rs) with
`cargo run -p gaga-core --example write`. The archive destination only
needs `std::io::Write`. Supply a byte slice or a `Read` stream for each file.

```rust
use gaga_core::{Codec, EntryMetadata, Writer};

fn archive_note() -> gaga_core::Result<(Vec<u8>, Vec<u8>)> {
    let mut archive = Vec::new();
    let mut index = Vec::new();
    let mut writer = Writer::new(&mut archive, Default::default())?;
    let metadata = EntryMetadata::default();
    writer.add_directory("notes", metadata)?;
    writer.add_file("notes/a.txt", metadata, Codec::Store, &b"abc"[..])?;
    writer.finish_with_index(&mut index)?;
    Ok((archive, index))
}
```

Add every parent directory explicitly. Sort complete paths by UTF-8 bytes,
including separators. For instance, `p`, `p-`, `p/x` is the correct order.
Select `Codec::Store` or `Codec::Zstandard` per file. Empty files always use
Store. The writer generates a new UUIDv4 by default.

`Writer::new` buffers the index in memory. For large indexes, pass two empty,
private, seekable scratch files to `Writer::with_spools`. A checkpoint closes
the current page and flushes buffers. The caller handles durable storage.
Call `finish()` for the archive alone or `finish_with_index()` for a pair.
Publish complete outputs only after finalization succeeds, with the archive
first. Discard incomplete outputs unless you keep a verified checkpoint.
`Writer::with_payload_prefix` rebuilds the index using the original header
and ordered entries for a complete payload prefix. The caller verifies the
bytes and positions the sink at the end of that prefix. For local jobs,
[`PackJobs`](#resume-local-packing) handles these steps.

## Reading an archive in Rust

Run the [in-memory example](crates/gaga-core/examples/read.rs) with
`cargo run -p gaga-core --example read`. A caller with a file handle can use
the same API through `FileSource`.

```rust
use gaga_core::{FileSource, Reader, ReadOptions};
use std::fs::File;

fn read_photo(file: File) -> gaga_core::Result<Vec<u8>> {
    let source = FileSource::new(file)?;
    let options = ReadOptions { max_output_bytes: 64 << 20, ..Default::default() };
    let reader = Reader::open(&source, options)?;
    let mut photo = Vec::new();
    reader.read_to("2024/birthday.jpg", &mut photo)?;
    Ok(photo)
}
```

Use `Reader::open_index` to browse a detached index with `entries("")` or
`lookup(path)`. Use `Reader::open_pair` when both objects are available.
Keep sources immutable for the reader's lifetime. For large files, stream
to a temporary destination and publish it only after `read_to` succeeds.
A checksum failure can occur after the last byte has been written.

## Testing an implementation

Start with the [binary test vectors](tests/vectors/) and compare your
reader's output with the [expected results](tests/vectors/manifest.json).
[Appendix D](docs/format-v1.md#appendix-d-binary-conformance-tests) covers
valid archives, damaged inputs, and checks for mismatched archive/index pairs.

Run `python3 tests/generate_vectors.py --check` with Python 3.10 or newer
to check that the fixtures match the generator. Omit `--check` to regenerate
them. The generator uses only the Python standard library.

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
from the same indexes. [Catalog plan](plan/10-catalog.md)

## Local CLI

Build and install from the repository root with Rust 1.91+ and a C toolchain.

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

### Selecting entries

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

Rust clients can reuse [`Selection::new`](crates/gaga-app/src/selection.rs)
with `selection.list(...)` and `selection.extract(...)`. Use
`Selection::literal` for names returned by a catalog or UI. The original
single-path `list` and `extract` functions retain literal semantics.

### Packing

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

### Resume local packing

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

Rust clients can use [`gaga_app::PackJobs`](crates/gaga-app/src/pack/jobs.rs)
with `create_pack`, `list`, `status`, `pause`, `resume` and `cancel`.
`OperationContext` reports cumulative progress. Cancelling its token stops
the worker and keeps the job available for resume.

### Resumable job states

Local packing, direct S3 packing and uploads share the same
[job controls](crates/gaga-app/src/job.rs). Run `gaga jobs --json` to see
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

### Reading and recovery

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

### Automation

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

Rust clients can call `gaga_app::pack`, `index`, `list`, `verify` and `extract`
directly. Pass an `OperationContext` for progress and cancellation. The
[local API test](crates/gaga-app/tests/local.rs) demonstrates the same
round trip without a CLI process.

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

### HTTP in Rust

Enable the `http` feature of `gaga-app`. Pass an
[`HttpSource`](crates/gaga-app/src/http.rs) directly to `gaga_core::Reader`,
or pass it to `ArchiveOptions::http` for listing, verification or extraction.
The [HTTP tests](crates/gaga-app/tests/http.rs) exercise both APIs.

```rust
use gaga_app::{ArchiveOptions, HttpSource, OperationContext};

fn list_remote(url: &str) -> gaga_app::Result<()> {
    let archive = ArchiveOptions::http(HttpSource::open(url)?, None);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    gaga_app::list(&archive, None, &mut ctx, |entry| {
        println!("{}", entry.path);
        Ok(())
    })?;
    Ok(())
}
```

Clone the source to reuse its in-memory metadata cache across operations
in one process. Each payload has its own response stream. A warm lookup
can fetch just the requested file. Cache hits describe the pinned version
and do not poll the server for changes. `HttpSource::open_with` accepts
`HttpOptions` for suffix length, retries and timeouts. By default a transient
failure before a response gets one retry, with 30-second connection,
response-header and individual I/O timeouts. A truncated body fails the
operation. A failed file never appears at its final extraction path.

## Reading from Amazon S3

The default CLI can browse a detached index while its archive is in
Deep Archive. Reading, listing and uploading never initiate restoration.
The [AWS setup guide](docs/aws-setup.md) includes separate example policies
for [daily access](docs/aws-daily-policy.json) and [restore requests](docs/aws-restore-policy.json).

### Choose an identity

**On an AWS workload**, give the job an appropriate EC2 instance role,
ECS task role or EKS workload identity. Run the commands without
`--profile`. The [AWS SDK credential chain](https://docs.aws.amazon.com/sdk-for-rust/latest/dg/credproviders.html)
can obtain and refresh temporary credentials without a browser or an AWS
CLI installation. Specify `--region` if the runtime does not provide one.

```sh
gaga whoami --region eu-west-1
gaga ls s3://my-archive/archives/photos.2024.ggi --region eu-west-1
```

**On a workstation**, use a named profile. For [AWS Login](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sign-in.html)
use AWS CLI 2.32.0 or newer and a daily IAM identity with
`SignInLocalDevelopmentAccess`. Sign in through your browser and check
the account and principal ARN before reading data.

```sh
aws login --profile backup
gaga whoami --profile backup --region eu-west-1
```

For [IAM Identity Center](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sso.html),
configure the profile once with `aws configure sso --profile backup`.
Run `aws sso login --profile backup` to renew a session. The SDK reads the
cached session. Gagarchive never prompts for access keys or launches a
browser. Local file commands do not initialize AWS clients.

- `--profile backup` selects only that profile and any credential sources
  it explicitly names. A missing or unusable profile fails the command.
- Without `--profile`, the SDK checks environment credentials, the shared
  profile, web identity, container credentials and EC2 instance metadata
  in order. `AWS_PROFILE` selects the shared profile in that chain.
  Existing environment credentials can therefore take precedence.
- Region selection starts with `--region`, followed by `AWS_REGION`,
  `AWS_DEFAULT_REGION`, the selected profile and EC2 instance metadata.

### Check an S3 destination

Run `gaga init` with a same-account bucket or a prefix ending in `/`.
The default check reads the caller identity, lists at most one key and
checks the bucket region. It needs `s3:ListBucket`. It leaves the AWS
profile, bucket settings and local configuration unchanged.

```sh
gaga init s3://my-archive/archives/ --profile backup --region eu-west-1 --dry-run --json
```

For a new bucket, see [guided creation](docs/aws-setup.md#create-a-bucket-with-gaga).
Only `--create-bucket` with explicit confirmation can create a bucket.
Use `--dry-run` for a read-only preview with no prompt. Successful
inspection does not establish upload permissions or audit bucket privacy.

The [Rust setup API](crates/gaga-app/src/s3/setup.rs) exposes the same
operations for callers with an STS-enabled `S3Client`. Inspect with
`client.inspect_setup(&prefix, &token)`, then call
`inspection.plan(SetupAction::UseExisting)` or
`inspection.plan(SetupAction::CreateBucket)`. Planning is local. Present
`plan.location()`, `plan.action()` and `plan.required_permissions()` to the
operator. Drop the plan to cancel or call `plan.apply(&token)` once after
approval. A create plan rechecks the identity and destination before writing.

### Find an index and extract a file

These examples assume the region is configured in the profile. Supply the
literal UTF-8 S3 key after the bucket name, preserving spaces and slashes.
Quote the URI in your shell.

```sh
gaga objects s3://my-archive/archives/ --indexes-only --profile backup
gaga ls s3://my-archive/archives/photos.2024.ggi 2024 --profile backup
gaga head s3://my-archive/archives/photos.2024.gga --json --profile backup

# Once the archive is readable, extract one verified file.
gaga extract s3://my-archive/archives/photos.2024.gga 2024/birthday.jpg \
  --index-url s3://my-archive/archives/photos.2024.ggi \
  -o ./restored --profile backup
```

`objects` paginates the entire prefix and filters keys locally. It requires
[`s3:ListBucket`](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html).
Reading a known `.ggi` directly skips bucket listing and never reads the
archive. `head` retrieves metadata only. Omit `--index-url` to use the
embedded index. `verify` reads all payloads, and `index` requires a local
`-o` destination.

The first signed range request pins the ETag and available version ID.
Later reads use `If-Match` and request that specific version when S3
returns a non-null version ID. If S3 returns the string `null`, Gaga
checks that value on subsequent reads and sends `versionId=null` only
when you explicitly pass `--version-id null`.
Grant [`s3:GetObject` and, for versioned reads,
`s3:GetObjectVersion`](https://docs.aws.amazon.com/AmazonS3/latest/API/API_GetObject.html)
on the intended objects. The CLI checks an explicitly provided index
against the archive before extraction.

### S3 in Rust

Enable the `s3` feature of `gaga-app`. The blocking
[`S3Client`](crates/gaga-app/src/s3/mod.rs) accepts per-client options,
a refreshable credential provider, a shared AWS SDK configuration or a
configured S3 client. Use `S3Client::from_config` to include STS identity
lookup. In an async host, run the operation on a blocking worker.

```rust
use gaga_app::{ArchiveOptions, OperationContext, s3::{AwsOptions, S3Client}};

fn browse(uri: &str) -> gaga_app::Result<()> {
    let client = S3Client::new(AwsOptions::default())?;
    let object = client.open(&uri.parse()?)?;
    let archive = ArchiveOptions::s3(object, None);
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    gaga_app::list(&archive, None, &mut ctx, |entry| {
        println!("{}", entry.path);
        Ok(())
    })?;
    Ok(())
}
```

Use `gaga_app::s3::AwsError::from_error(&error)` to distinguish authentication,
authorization, region and storage-state failures. A missing archive entry
remains `ErrorKind::NotFound`. For direct Format API use, pass the opened
`S3Source` to `gaga_core::Reader`. See the [S3 integration tests](crates/gaga-app/tests/s3.rs).

## Storing archives in Amazon S3

**Experimental.** Keep your original files. Use a private test bucket and
review the plan before uploading. Add `--resumable` to
[pack directly to S3](#resume-direct-packing-to-s3) or
[upload an existing archive](#resume-an-existing-archive-upload) with
checkpoints. A one-shot transfer must restart after an interruption.

```sh
gaga pack ./photos -o s3://my-archive/archives/photos.2024.gga --dry-run
gaga pack ./photos -o s3://my-archive/archives/photos.2024.gga --progress
gaga upload ./photos.2025.gga s3://my-archive/archives/ --storage-class STANDARD
```

`pack` streams a new archive directly to S3. `upload` verifies an existing
local archive and then reads it again to transfer it. It uses the embedded
index even if a local sibling exists. Give `upload` an explicit destination
ending in `.gga` or a prefix ending in `/` to keep the local filename.
Both commands always publish a sibling index. The archive defaults to
`DEEP_ARCHIVE`. Use `--storage-class STANDARD` for immediate access.

| Example object key | Storage class | Purpose |
| --- | --- | --- |
| `archives/photos.2024.gga` | S3 Glacier Deep Archive | Long-term storage of the complete archive |
| `archives/photos.2024.ggi` | S3 Standard | Immediate access to paths, sizes, and file locations |

### Plan a transfer

Add `--dry-run` to either command for both destinations, the maximum
encoded sizes, part size and an estimate of additional local space.
It creates a temporary local inventory for packing and sends no S3
requests. AWS configuration such as region resolution still applies.
Use `--work-dir` to select an existing directory on a suitable filesystem.
The default is the system temporary directory. Keep this directory private.

The uploader keeps one replayable part on disk and waits for the service
to confirm its [SHA-256 checksum](https://docs.aws.amazon.com/AmazonS3/latest/userguide/checking-object-integrity-upload.html)
before releasing the file. Parts start at 256 MiB and grow when necessary
to fit the [S3 multipart limits](https://docs.aws.amazon.com/AmazonS3/latest/userguide/qfacts.html).
Allow additional space for the inventory, SQLite journal and index spools.
`--progress` reports bytes processed locally. Wait for a successful exit
before treating both objects as published.

### Publication and failure handling

The client checks both names before uploading. This requires
[HeadObject access and ListBucket to distinguish an absent key](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html).
Allow multipart writes, aborts and metadata reads on both destinations and
on `.gaga/jobs/` in the same bucket. Allow deletion of staging objects,
including their specific versions in a versioned bucket. Restrict access to
that prefix because the index contains file names. The uploader sets no
public ACL. Bucket policies still apply.

1. The uploader saves the index locally and stages a Standard copy at
   `.gaga/jobs/<job-uuid>/index.stage`. Its metadata records the archive UUID,
   the whole-index SHA-256 and the final UTF-8 index key in standard Base64
   under `x-amz-meta-gagarchive-index-key-b64`. New staging objects also
   record the archive's multipart SHA-256 checksum and part count under
   `x-amz-meta-gagarchive-archive-composite-sha256`.
2. It completes the archive, checks its metadata, length and composite
   checksum, then publishes and checks the sibling index. Each publication
   uses [If-None-Match](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html).
   A failed precondition exits with code 7. A concurrent write (HTTP 409)
   leaves the outcome uncertain. The client disables automatic retries of
   completion requests and keeps recovery files when ownership is unclear.
   The two objects become visible separately.
3. On success the uploader removes the staging copy and temporary data.
   For a one-shot transfer with uncertain publication, inspect the reported
   job directory and staging key. Keep the local `pending` file and
   `index.stage`. If the archive was published, follow the
   [index recovery procedure](#recover-an-index-without-a-local-journal).
   A crash can leave incomplete multipart uploads in the bucket.

### Resume direct packing to S3

Use a persistent jobs directory outside the input tree. Keep it private
and available across restarts. The default is `$HOME/.local/state/gaga/jobs`.
Override it consistently with `--jobs-dir` or `GAGA_JOBS_DIR`. Run
`--dry-run` separately before starting the job. Resumable commands use
the jobs directory for scratch space and reject `--work-dir`.

```sh
gaga pack ./photos -o s3://my-archive/archives/photos.gga --resumable --progress
gaga jobs --json
gaga pause <job-id>
gaga resume <job-id> --progress
```

The initial scan freezes the list of paths. Once the CLI prints the job
ID, Ctrl+C stops the worker and preserves its checkpoints. A second
terminal can request a pause. Use the same job ID after an outage or
after renewing credentials. Grant `s3:ListMultipartUploadParts` as well as
the [publication permissions](#publication-and-failure-handling) above.

- The worker stores one archive part locally, alongside the inventory,
  journal and index files. Each completed entry and each full part gets
  a checkpoint. The service confirms a part before the worker releases
  its bytes. The full archive never needs to fit on local disk.
- `gaga jobs --json` reports `kind` as `s3-pack`. While `estimated` is true,
  `archive_bytes` is an upper bound. `confirmed_bytes` counts acknowledged
  archive parts. The exact size becomes available after encoding the index.
- Resume checks remote receipts, repeats an unacknowledged part from disk
  and verifies the saved local tail. Completed entries need no further
  access to their originals. Later additions are ignored. Changed or
  missing pending inputs stop the job. Keep the same Zstandard version
  for `auto` or `zstd`.
- A file interrupted between part boundaries is read again from its
  beginning. Generated bytes up to the checkpoint must match the recorded
  SHA-256 before more bytes can be appended. A single very large file can
  require significant local work even when most parts are already on S3.
  The worker also supports an interruption inside the embedded index.
- If a previously confirmed part has disappeared or changed, the direct
  job stops. Cancel the idle job before archive completion and start a new
  one from the original data. Preserve the local journal through final
  index publication. If the journal is lost after the archive has been
  published, [recover the index from S3](#recover-an-index-without-a-local-journal).

For Rust, call [`UploadJobs::create_pack`](crates/gaga-app/src/s3/jobs.rs)
with `PackOptions::s3`, transfer settings and profile or region hints.
Leave `TransferOptions::work_dir` unset. Use `UploadJobs::resume` with a
freshly configured client. Both direct jobs and existing archive uploads
share the same status and cancellation methods.

### Resume an existing archive upload

Use `--resumable` when starting an upload of a local `.gga`. Choose a
private, persistent jobs directory on a filesystem that supports file locks.
The default is `$HOME/.local/state/gaga/jobs`. Override it consistently with
`GAGA_JOBS_DIR` or `--jobs-dir`. This directory holds a SQLite journal,
the embedded index and up to one part awaiting confirmation. The job
records its profile and region. Credentials come from the SDK on each run.

```sh
gaga upload ./photos.gga s3://my-archive/archives/ --resumable --progress
gaga jobs --json
gaga pause <job-id>
gaga resume <job-id> --progress
```

The initial local verification must finish before the CLI prints a job ID.
Once you have the ID, Ctrl+C stops the worker and preserves the job. From
another terminal, `pause` requests a stop at a part boundary. Use `jobs`
to see the current phase and confirmed archive bytes, even when offline.
Only one worker can resume a given job at a time. Keep the source archive
unchanged and in place until the transfer completes.

The AWS SDK retries transient part failures with bounded backoff. If
attempts run out, run `gaga resume <job-id>` when connectivity returns.
After an expired session (exit code 10), renew the profile or wait for the
workload role to refresh and resume. The new process obtains credentials
through the SDK. Automatic retries are disabled for multipart completion
because a lost response can hide a successful publication.

On resume the client checks [all pages of ListParts](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListParts.html).
Allow `s3:ListMultipartUploadParts` in addition to the permissions above.
It reuses parts matching the recorded size, checksum and ETag. If the
worker died before recording a receipt, it sends the saved bytes again
under the same part number. If S3 has removed the multipart upload, start
a new job. A lost completion response triggers an identity, size and
checksum check before the client continues with the missing publication.

Use `gaga cancel <job-id>` to discard an idle upload before archive
completion starts. A confirmed conflict with another writer also allows
cancellation. If completion is uncertain, resume the job to protect the
recoverable index. Published archives are never deleted. Terminal jobs
retain their journal and appear in `jobs`. Resuming a completed job sends
no data. Keep the journal private, as it contains local paths and S3 keys.

The [Rust job API](crates/gaga-app/src/s3/jobs.rs) exposes
`UploadJobs::create_upload`, `list`, `status`, `pause`, `resume` and `cancel`.
Supply an S3 client on each run and use `OperationContext` for progress.
See [job states](#resumable-job-states) and the [step 08 acceptance tests](plan/08-resumability.md#acceptance).

### Recover an index without a local journal

Use `gaga resume <job-id>` when you still have the job. If the journal
was lost or a one-shot transfer failed **after publishing the archive**,
you can recover the sibling index on another machine. Find the staging
object in the same bucket, then pass its full URI to `recover-index`.

```sh
gaga objects s3://my-archive/.gaga/jobs/
gaga recover-index s3://my-archive/.gaga/jobs/1bd69433-3701-4a8a-bc4a-c9da5a3adf73/index.stage
```

Choose a trusted stage and stop any worker still publishing the pair.
The command reads the destination from the stage metadata. It downloads
the index and checks its SHA-256, structure, UUID and declared archive
size. It uses only metadata requests on the `.gga`, so a Deep Archive
object can stay offline. It compares job IDs and the archive's composite
checksum when recorded. Older stages can lack that checksum. Only a
later comparison with the embedded index can verify the full pairing.

The command publishes a missing `.ggi` in Standard storage with a
conditional write. If the sibling already exists, its metadata and
content must match. After verification the command removes the selected
staging object, including its specific version when available. If a
response was lost and the stage still exists, repeat the command. A
conflict leaves the existing sibling and the stage intact.

Allow reads of the staging object and existing index, metadata reads of
the archive, multipart writes and aborts on the sibling, and conditional
deletion of the stage. Use `--work-dir` for temporary space large enough
for the index and one part. Recovery cannot finish an unpublished archive
or resume its multipart upload without the original journal.

Rust callers can use [`S3Client::recover_index`](crates/gaga-app/src/s3/recovery.rs)
with a staging `S3Uri`, `RecoveryOptions` and `OperationContext`.
`RecoveryReport::already_published` records whether the command found and
verified a previously published index.

### Upload from Rust

Enable the `s3` feature of `gaga-app`. Both `S3Client::pack` and
`S3Client::upload` return a single-use [transfer](crates/gaga-app/src/s3/transfer.rs).
Inspect the plan before calling `execute`. Dropping an unused transfer
discards its local workspace.

```rust
use gaga_app::{OperationContext, PackOptions, Result, s3::{S3Client, Transfer}};

fn plan_photos(client: &S3Client, ctx: &OperationContext<'_>) -> Result<Transfer> {
    let options = PackOptions::s3("./photos", "s3://my-archive/photos.gga".parse()?);
    let transfer = client.pack(&options, Default::default(), ctx)?;
    println!("Up to {} archive bytes", transfer.plan().max_archive_bytes);
    Ok(transfer)
}
```

See the [integration tests](crates/gaga-app/tests/upload.rs) for execution,
part receipts, validation and failure handling.

### Find and restore a file

Suppose you remember `birthday` in the filename and want to check two
years of photos. Search the `.ggi` objects in S3 Standard with a glob at
any directory depth. If the match is in the 2024 index, preview restoration
of its sibling `.gga`. S3 restores the **whole archive object** before
its file data can be read by range.

```sh
gaga ls s3://my-archive/archives/photos.2023.ggi '**/*birthday*.jpg'
gaga ls s3://my-archive/archives/photos.2024.ggi '**/*birthday*.jpg'
archive='s3://my-archive/archives/photos.2024.gga'
gaga restore "$archive" --dry-run --tier bulk --days 7
```

`--dry-run` sends only [HeadObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html).
It shows the object size, storage class, version when available, current
state and proposed action. In `--json` output, `size` is the full archive
size and `restore_bytes` is zero if no new request is needed. Neither
field estimates the monetary cost.

**The following restore command can incur AWS charges.** It requests a
temporary copy. The defaults are `--tier bulk` and `--days 1`. Use
`--tier standard` for faster retrieval or supply another positive number
of days. Only the explicit request requires
[`s3:RestoreObject`](https://docs.aws.amazon.com/AmazonS3/latest/API/API_RestoreObject.html)
in addition to the read permissions above.

```sh
gaga restore "$archive" --tier bulk --days 7
gaga status "$archive" --json
```

S3 tracks the request. Check status from any authorized machine after
signing in again. No local job ID, file path or `.ggi` is required.
`status` reads only metadata. Check `available` before extracting.

| State | Meaning |
| --- | --- |
| `online` | The storage class allows immediate reads. |
| `cold` | No temporary copy or pending request is reported. |
| `restoring` | S3 is preparing the copy. Check again later. |
| `restored` | The copy is readable until `expires_at`. |
| `expired` | S3 returned an expiration date that has passed. |

Once S3 removes the restore header, a previously expired copy looks cold.
Missing objects, denied access and invalid metadata return errors.
Temporary restores support Deep Archive and Glacier Flexible Retrieval.
Archived Intelligent-Tiering objects require a different workflow.

Each `restore` rechecks S3 first. Available and pending copies are left
alone. The JSON field `state_before` describes that check. An `accepted`
action means S3 accepted the request. If the response is lost, check
`status` before trying again. Gaga disables automatic retries of the
restore submission.

For versioned buckets, pass the same `--version-id` from the preview to
`restore`, `status` and `extract` to follow that exact version. Without it,
each invocation starts with the current key. Keep unversioned keys stable
throughout restoration and extraction.

```sh
# Once available, extract the path returned by the search.
gaga extract "$archive" 2024/events/birthday.jpg -o ./restored

# Or read a specific version and match a supplied external index.
gaga extract "$archive" 2024/events/birthday.jpg --version-id "$version" \
  --index-url s3://my-archive/archives/photos.2024.ggi -o ./one-file
```

The [Rust API](crates/gaga-app/src/s3/restore.rs) exposes
`S3Client::plan_restore`, `restore` and `restore_status`. Use
`open_version` to pin a later read. [Index pairing](docs/format-v1.md#63-matching-an-external-index)
and file verification run during extraction. A metadata check alone cannot
verify the archive contents.

### Optional metadata for offline matching

When uploading the `.gga` object, you can set two fields in its
[S3 object metadata](https://docs.aws.amazon.com/AmazonS3/latest/userguide/UsingMetadata.html).
They let a client check a candidate index against the recorded values via
[`HeadObject`](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html)
while the archive is offline.

| Header | Value |
| --- | --- |
| `x-amz-meta-gagarchive-id` | Archive UUID in canonical text form |
| `x-amz-meta-gagarchive-index-sha256` | Lowercase hexadecimal SHA-256 of the entire `.ggi` file, including its magic and footer |

The footer's `root_digest` covers only the index root. Omit the whole-index
hash if the index exceeds SHA-256's input length limit. Matching metadata
helps identify a candidate archive. The reader still needs to check the
archive itself before extraction.

## Why group small files?

Object stores charge for requests as well as storage. Consider the example
from the [original README](https://github.com/alxgsv/gagarchive/blob/66fbcb0ccadc072fae806f2123fe7f48386eccb1/README.md),
first committed on December 13, 2017. At an illustrative price of $0.005 per
1,000 PUT requests, storing 1 TB of data costs the following in initial
upload requests.

| Layout | PUT requests | Request cost |
| --- | ---: | ---: |
| Individual 10 KB files | 100,000,000 | $500.00 |
| 100 MB archives with embedded indexes | 10,000 | $0.05 |
| The same archives plus one external index per archive | 20,000 | $0.10 |

This estimate uses decimal units and one PUT per object. It ignores
compression, index overhead, multipart uploads, storage, and retrieval fees.

## Related projects

If you need one photo from years of archives, use the `.ggi` files to find
the `.gga` that contains it. The CLI previews, requests, and checks the
restore for that object. S3 makes a temporary copy of the **whole `.gga`
object** available. The client then fetches the index metadata it needs
and the selected file's byte range. Each `.gga` embeds its own index, so
you can also read the restored archive on its own if you lose the `.ggi`.
[Find and restore a file](#find-and-restore-a-file) ·
[AWS restore documentation](https://docs.aws.amazon.com/AmazonS3/latest/userguide/restoring-objects.html)

- **COTAR** stores path hashes and byte locations in `.tar.index`. A
  readable index can locate a file by its exact path before S3 restores
  the TAR. To discover a path from a partial name or a glob while the TAR
  is offline, you would need to keep a separate listing of the original
  paths. Gagarchive's `.ggi` already contains those paths and can be
  scanned directly.
  [COTAR core documentation](https://github.com/linz/cotar/tree/master/packages/core#readme)
- **CloudZip** reads the central directory from the ZIP object. Its normal
  listing and extraction commands both have to wait until that object is
  readable. [CloudZip README](https://github.com/ozkatz/cloudzip#readme)
- **ARCX** also keeps its manifest inside the archive, so remote listing
  has to wait for restoration. Extraction then reads the manifest and
  decompresses the blocks that contain the requested file, which may
  also contain other files. [ARCX README](https://github.com/HighpassStudio/arcx#readme)
- **MinIO zipindex** preserves file names in a compact ZIP index that can
  be generated and saved before the ZIP moves to Deep Archive. The Go
  library leaves index discovery, searching across archives, and the S3
  restore workflow to the application.
  [zipindex README](https://github.com/minio/zipindex#readme)
- **AWS Small Files Archiver** can browse cold TARs through a shared
  S3 Tables manifest. Its range-based extraction works on restored,
  uncompressed TARs. Gagarchive needs only the per-archive `.ggi` for
  offline browsing and supports range extraction with per-file compression.
  [Small Files Archiver README](https://github.com/aws-samples/small-files-archiving-solution#readme)
- **Kopia** keeps deduplicated snapshots in a shared backup repository.
  Its documentation says the repository requires storage with immediate
  reads and excludes delayed-access classes such as Deep Archive.
  [Kopia storage classes](https://kopia.io/docs/advanced/storage-tiers/)

ZIP64 with a separate index is a viable way to retain ZIP compatibility.
The ZIP64 format keeps the central directory inside the archive, so that
workflow needs an additional index format and tools that can publish and
browse the index independently. Gagarchive specifies both representations
of the same paged index and ships the tools to use them together.
[ZIP format specification](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT)

## License

Gagarchive is available under the [BSD Zero Clause License](LICENSE) (0BSD).
You can use, change, sell and redistribute it for any purpose, with no
attribution required. Third-party dependencies keep their own licenses.
