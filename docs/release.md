# Gagarchive 0.1.0

Release candidate for the Unix CLI and Rust libraries. The binary format is
[draft v1, 2026-12-18](format-v1.md). Keep the original files and test
recovery before relying on a backup. S3 and resumable jobs are experimental.
The maintainer reports running the paid AWS check. The measurements below
come from local simulation.

## What ships

- `gaga` creates and checks archives, searches offline indexes and extracts
  selected paths. Native packages include HTTP and S3. A local-only build
  uses `--no-default-features`.
- The source archive includes `gaga-core`, `gaga-app`, the CLI, Cargo.lock,
  the specification and the corresponding test vectors. The two libraries
  ship as path dependencies in one workspace. They are unpublished on crates.io.
- The `gaga-desktop` disk image holds the [desktop app](https://github.com/alxgsv/gagarchive/blob/v0.1.0/desktop/README.md)
  preview for Apple Silicon. It needs no CLI. The rest of this guide covers
  the CLI and libraries.
- Language bindings follow a separate release schedule.

## Install with the script

```sh
curl -fsSL https://raw.githubusercontent.com/alxgsv/gagarchive/main/install.sh | sh
```

The script finds the latest release for your system and checks its SHA-256.
On macOS it also checks the Developer ID signature and the notarization.
On Linux the checksum detects corruption only, because it comes from the same
place as the download.

It installs `gaga-<version>` into `~/.local/bin`, links `gaga` to it and adds
the directory to PATH in your shell configuration. Run it again to upgrade.
Older versions stay beside the new one, so you can finish their jobs.

Pass options after `sh -s --`:

| Option | Effect |
| --- | --- |
| `--version 0.1.0` | Install this release. Use it to go back to an older one. |
| `--dir /usr/local/bin` | Install into another directory |
| `--no-modify-path` | Leave the shell configuration alone |

To uninstall, remove `gaga` and every `gaga-<version>` from that directory,
then the `# Gagarchive` lines from your shell configuration. For fish, remove
`~/.config/fish/conf.d/gaga.fish`.

## Verify and install by hand

Download the `gaga-cli` tarball for your host and `SHA256SUMS` together
from a trusted source. The Linux build needs x86-64 and glibc 2.34 or newer.
The manifest detects corruption. It cannot authenticate a download if the
manifest itself was replaced.

```sh
shasum -a 256 --ignore-missing -c SHA256SUMS  # or sha256sum on Linux
```

Continue only if every file you downloaded passes. For an Apple Silicon Mac, unpack and try
the executable before putting it on your PATH. Use the corresponding host
name for a Linux build. These are native builds. For macOS releases,
verify the Developer ID signature and check the notarization ticket
online before installation. Apple serves the ticket for a standalone
CLI [online](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow).
Skip the installation if verification fails. Local previews are for testing.

```sh
tar -xzf gaga-cli-0.1.0-aarch64-apple-darwin.tar.gz
codesign --verify --strict --check-notarization gaga-cli-0.1.0-aarch64-apple-darwin/gaga
mkdir -p "$HOME/.local/bin"
install -m 755 gaga-cli-0.1.0-aarch64-apple-darwin/gaga "$HOME/.local/bin/gaga-0.1.0"
export PATH="$HOME/.local/bin:$PATH"
gaga-0.1.0 --version
```

Use the versioned executable during testing. For a first install with no
existing `gaga`, create a link with `ln -s gaga-0.1.0 "$HOME/.local/bin/gaga"`.
For a source install, use Rust 1.94.1 or newer, Cargo and a C toolchain on
macOS or Linux. The first fetch needs access to the dependency registry.

```sh
tar -xzf gagarchive-0.1.0-source.tar.gz
cd gagarchive-0.1.0-source
cargo install --locked --path crates/gaga-cli
```

For a separate Rust application beside the extracted workspace, add these
entries to its Cargo.toml. Omit unused dependencies or features. Keep the
whole workspace together and commit the application's resolved lockfile.

```toml
[dependencies]
gaga-core = { path = "../gagarchive-0.1.0-source/crates/gaga-core" }
gaga-app = { path = "../gagarchive-0.1.0-source/crates/gaga-app", features = ["http", "s3"] }
```

## Prove local recovery

In a new directory, run the installed command with both index arrangements.
The two comparisons should finish silently.

```sh
mkdir original
printf 'a first backup\n' > original/note
gaga pack original -o check.gga --index
mv check.gga offline
gaga ls check.ggi
mv offline check.gga
gaga verify check.gga
gaga extract check.gga -o paired
diff -r original paired
mv check.ggi spare.ggi
gaga verify check.gga
gaga extract check.gga -o embedded
diff -r original embedded
gaga index check.gga
cmp spare.ggi check.ggi
```

## Compatibility and upgrades

| Surface | 0.1.0 contract | Upgrade path |
| --- | --- | --- |
| Archive and detached index | Draft v1 revision dated 2026-12-18. Store and Zstandard, byte-sorted UTF-8 paths, one archive per index. | Keep both originals, the matching reader and [fixtures](../tests/vectors/manifest.json). Verify and extract into a new directory before repacking for a future incompatible format. |
| Rust APIs | Both libraries are 0.1.0. The format crate works independently. Application filesystem operations require Unix. | Pin the source release and rebuild the consumer. API compatibility is separate from the byte format. |
| CLI | 0.1.0 flags, JSON Lines and [exit codes](cli.md#automation). | Keep the previous executable. Check scripts against each new release before switching PATH. |
| Private SQLite journals | Local pack and existing archive upload each use user_version 1 in separate stores. Direct S3 pack uses user_version 2. | Resume with the originating build, paths and job directory. Cross-release migration is untested. |

Finish or cancel idle jobs with the old binary before upgrading. Keep the
original workspace and partial output if a job is interrupted. Compressed
jobs can require the same Zstandard version. Never edit a journal version
to force a resume. A submitted restore can be checked using S3 status after
signing in again. It has no local job journal.

Full verification decodes every payload. Browsing an index alone cannot
establish payload integrity. The default format reader limits the root and
retained directory paths to 64 MiB each and total decoded output to 16 TiB.
The v1 Zstandard window limit is 8 MiB. Use a filesystem supporting hard
links for local publication. Case or normalization collisions can stop
extraction after earlier files have been written. Choose a fresh destination
that can represent the original names. Links, ownership, extended attributes
and encryption are outside v1. Protect indexes as sensitive metadata.

## CLI and application operations

The CLI uses the public [Rust API](rust.md). Links to source and tests in
this guide refer to the source package. Local operations require no optional
features. For URL reads enable [HTTP](../crates/gaga-app/src/http.rs)
or [S3](../crates/gaga-app/src/s3/mod.rs) on `gaga-app`. HTTP needs a strong
ETag and exact range responses. All AWS commands require the `s3` feature.

| CLI | Public operation | Success and failure checks |
| --- | --- | --- |
| `pack` | [pack](../crates/gaga-app/src/pack.rs), [PackJobs::create_pack](../crates/gaga-app/src/pack/jobs.rs) | [Local](../crates/gaga-cli/tests/local.rs), [worker restart](../crates/gaga-cli/tests/pack_jobs.rs) |
| `ls`, `extract` | [Selection::list](../crates/gaga-app/src/selection.rs), [Selection::extract](../crates/gaga-app/src/extract.rs) | [Selectors and collisions](../crates/gaga-app/tests/selection.rs), [range reads](../crates/gaga-cli/tests/http.rs) |
| `index`, `verify` | [index, verify](../crates/gaga-app/src/archive.rs) | [Integrity and mismatched pairs](../crates/gaga-app/tests/local.rs) |
| `init` | [S3Client::inspect_setup, SetupInspection::plan, SetupPlan::apply](../crates/gaga-app/src/s3/setup.rs) | [Confirmation and failures](../crates/gaga-cli/tests/s3.rs) |
| `whoami`, `head`, `objects` | [S3Client::identity](../crates/gaga-app/src/s3/auth.rs), [head, list_objects](../crates/gaga-app/src/s3/mod.rs) | [Credentials and object access](../crates/gaga-cli/tests/s3.rs) |
| S3 `pack`, `upload` | [S3Client::pack, upload, Transfer::execute](../crates/gaga-app/src/s3/transfer.rs), [UploadJobs::create_pack, create_upload](../crates/gaga-app/src/s3/jobs.rs) | [Receipts, collisions and retries](../crates/gaga-app/tests/upload.rs) |
| `jobs`, `pause`, `resume`, `cancel` | [PackJobs](../crates/gaga-app/src/pack/jobs.rs) and [UploadJobs](../crates/gaga-app/src/s3/jobs.rs) expose list, status, pause, resume and cancel | [Local jobs](../crates/gaga-app/tests/pack_jobs.rs), [upload jobs](../crates/gaga-cli/tests/upload.rs) |
| `restore`, `status` | [S3Client::plan_restore, restore, restore_status](../crates/gaga-app/src/s3/restore.rs) | [Session renewal and invalid arguments](../crates/gaga-cli/tests/s3.rs) |
| `recover-index` | [S3Client::recover_index](../crates/gaga-app/src/s3/recovery.rs) | [Staged publication and conflicts](../crates/gaga-app/tests/upload.rs) |

## Local qualification record

Apple Silicon macOS, Rust 1.94.1, optimized 0.1.0 CLI, loopback S3 with
fixture credentials and a single SDK attempt. The [consumer](../release/consumer.rs)
ran in a separate Cargo workspace with core alone, local operations and both
adapters. The [40 fixture files](../tests/vectors/) cover the draft revision.
Tests include corrupt indexes and payloads, large logical offsets,
case and Unicode aliases, unsafe extraction paths and interrupted workers.
Offset tests use synthetic sources.

The [recovery test](../release/check.py) first archived a 64 MiB generated
file alone, then included it with 4,096 compressible files and an empty
directory. The detached listing contained both Store and Zstandard files.
After each upload the CLI discovered the index by prefix and fetched the
large file through S3 ranges. The fixture exported the accepted objects
for local comparison. With the archive hidden, the CLI browsed the index.
With both objects present and again with only the archive, it verified and
extracted all entries and compared every relative path and file digest.

| Loopback run | S3 requests | Archive bytes resent | Job files at interruption |
| --- | ---: | ---: | ---: |
| Normal | 26 | 0 | — |
| Connection closed after accepting part 1 | 30 | 67,558,993 | 67,928,280 B |
| Worker killed before acknowledgment | 30 | 67,558,993 | 67,928,280 B |

The archive fit in one part. Counts include discovery and the remote file
read. Scratch sizes sum logical file lengths in the jobs directory at
interruption. Peak RSS among completed CLI processes in one run was
21,397,504 bytes, excluding the fixture. Measurements vary by host.
These results cover local simulation only.

| Recovered content | SHA-256 |
| --- | --- |
| Large file | `bb188130f8bace65c70ca96fa057f07b7f45f5cd5a32f7c4cf2e02cead85e929` |
| Sorted JSON path-to-digest map, directories represented by null | `ab2fe8e5a901009ab021e6ecc2daef0674c12bce3184f2d5f34c092b4993ec1f` |

## Live AWS check

**Paid, manual, outside CI.** Before claiming verified Deep Archive recovery,
the bucket owner must agree to storage, request, restore, transfer and
possible early deletion charges and own cleanup. Use a disposable private
bucket, a unique prefix, a small non-sensitive input directory and the
[candidate credentials and policies](aws-setup.md). Record the build,
region, storage classes, version IDs, timestamps and comparison results.

1. Verify the account with `gaga whoami`. Run the opt-in collision check from
   the source workspace with the approved bucket. It leaves two objects
   under `gaga-tests/` for inspection.
   ```sh
   GAGA_TEST_BUCKET="$bucket" cargo test --locked -p gaga-app --features s3 \
     --test upload live_s3_storage_classes_and_collision -- --ignored --exact --nocapture
   ```
2. Set `prefix` to the unique `s3://bucket/path/` and run
   `gaga pack original -o "${prefix}check.gga"`. Confirm DEEP_ARCHIVE and
   STANDARD with `gaga head` on the archive and sibling. Find the index
   with `gaga objects "$prefix" --indexes-only`. Copy the .ggi locally using
   the AWS console and list it offline before restoring anything.
3. Follow the [restore procedure](s3.md#find-and-restore-a-file). Preview,
   submit once, record the pending state, renew the login and check status
   until available. Pin the same version where applicable.
4. Extract to fresh directories with an explicit index URL and again with
   only the archive. Compare both trees with `diff -r`. Record failures.
5. Have the owner remove the test objects, versions and any incomplete
   multipart uploads under the recorded test keys according to retention
   policy. Include the collision test objects and any staging remnants.
