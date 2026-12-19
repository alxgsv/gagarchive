# Developing Gagarchive

For the libraries and CLI, use Rust 1.91.0 or newer with Cargo, rustfmt
and Clippy, plus Python 3.10+
for the independent [fixture generator](tests/generate_vectors.py).
A C toolchain builds the bundled Zstandard and SQLite libraries.
Local filesystem operations in `gaga-app` and `gaga-cli` require Unix.
Run these commands from the repository root. Only the initial dependency
fetch needs network access. No AWS account or credentials are needed.

```sh
cargo fetch --locked
python3 tests/generate_vectors.py --check
cargo fmt --all -- --check
cargo build --frozen -p gaga-core --no-default-features
cargo tree --frozen -p gaga-core --all-features --target all --edges normal,build
cargo clippy --frozen --workspace --all-targets -- -D warnings
cargo build --frozen --workspace
cargo test --frozen --workspace
cargo run --frozen -p gaga-core --example read
cargo run --frozen -p gaga-core --example write
```

## Library boundaries

Follow the [implementation plan](plan/01-workspace.md). Add public library
tests before connecting an operation to a CLI command or UI.

- [gaga-core](crates/gaga-core/src/lib.rs) handles v1 bytes. CI compares its
  production and build dependencies against the
  [reviewed crate names](.github/core-dependencies.txt). Review changes
  to the dependencies of SHA-256, Zstandard and OS randomness before
  updating that list. Keep cloud SDKs, databases, terminal tools and language
  runtimes outside this library.
- [gaga-app](crates/gaga-app/src/lib.rs) owns operation policy, progress and
  cancellation. The [public API tests](crates/gaga-app/tests/public_api.rs)
  exercise both libraries from an external caller. Error sources may contain
  sensitive details. Keep them out of logs and user-visible diagnostics.
- [gaga-cli](crates/gaga-cli/src/main.rs) builds the [local CLI](README.md#local-cli).
  Run `cargo run --frozen -p gaga-cli -- --help` to see the commands.

## Local workflow tests

Run `cargo test --frozen -p gaga-app --test local` first, then
`cargo test --frozen -p gaga-cli --test local`. Both use the same
[fixture tree](tests/support/local.rs). Set `TMPDIR` to choose a writable
location for test workspaces.
The CLI tests invoke the compiled binary and compare its listing and
error handling with the public API. Run
`cargo test --frozen -p gaga-app --test selection` to check glob matching,
literal names, duplicate suppression and safe extraction. The disk exhaustion test uses a
SQLite page limit to trigger `SQLITE_FULL` without filling the host disk.

On macOS, two opt-in tests exercise real `ENOSPC` during local packing
and direct packing to loopback S3. Each uses `hdiutil` to create, mount
and detach a private 32 MiB HFS+ image under `TMPDIR`. The tests check
the device and available space before filling the image. Use the exact
filter below to keep the paid AWS test excluded.

```sh
cargo test --frozen -p gaga-app --features s3 --test pack_jobs --test upload real_disk_full -- --ignored --test-threads=1
```

## Desktop preview

The [desktop workspace](desktop/Cargo.toml) has its own lockfile and Rust
version so the libraries and CLI build independently of the windowing stack.
The desktop crate enables the `gaga-app` `s3` feature for explicit S3
locations; the root CLI and library workspace keep their own independent
features. [GPUI Kit](https://github.com/longbridge/gpui-kit) re-exports
[GPUI](https://github.com/zed-industries/gpui) and provides the controls,
icons and test harness. The [window](desktop/src/main.rs) runs archive I/O
on background tasks. The [view](desktop/src/view.rs) renders the current
page and handles input in Rust. The [application menu](desktop/src/menu.rs)
shares actions with keyboard shortcuts. On macOS, [AppKit](desktop/src/macos.rs)
supplies the accent color and file type icons. Icon lookups use the extension
or folder type and never access an entry on disk.

On macOS with Xcode and Rust 1.100 or newer, run the following commands
after the workspace tests.

```sh
cd desktop
cargo fetch --locked
cargo fmt --all -- --check
cargo clippy --frozen --all-targets -- -D warnings
cargo test --frozen
cargo run --frozen
```

The [native browser tests](desktop/src/browser.rs) exercise filtering,
offline browsing, literal extraction and changes between listing and
extraction. S3 browser tests use the shared loopback fixture from
[`tests/support/s3.rs`](tests/support/s3.rs) with an injected test provider.
They pin and browse explicit S3 archives and detached indexes, reject changed
objects after pinning, keep detached indexes browsing-only, and check that
extraction rechecks identity and pairing without sending a restore request. For a manual check, follow the
[desktop walkthrough](README.md#desktop-preview).
Filter for `Фото/🪿` in both fixtures. The detached index should allow
browsing only. Extract from the archive into a fresh directory, then repeat
and check that the original file remains intact. Check several entries with
**Space** and **Shift+↑/↓**, verify the inspector totals, then extract the
selection into another fresh directory. Create an archive from a
folder with **New Archive…** or by dropping the folder on the window, try
the compression and external-index options, cancel the destination picker
once, then confirm that the result opens and shows the source files. Try **Resumable** creation, or start a resumable job with
`gaga pack <folder> -o <archive> --resumable`, then open **Jobs…** in the app
and check pause, resume and cancel against the shared job store. With a
configured AWS profile or environment, try **Open S3…** with explicit `.ggi`
and `.gga` locations; keep credentials out of the app and its settings. Start
a resumable S3 upload or direct pack with the CLI, then check that **Jobs…**
lists its kind, phase, confirmed and estimated bytes, and lets you pause,
resume and cancel it without exposing credentials. Try **New Archive…** with
**Destination → S3 archive**, review the estimate, and start a small private
test upload in Standard or Deep Archive mode; verify that Standard opens the
archive and Deep Archive opens its `.ggi` index for browsing.

The [GPUI tests](desktop/src/tests.rs) run as part of `cargo test`. They
mount the production view in a test window, simulate path picker responses
and input method composition, and exercise keyboard navigation, creation,
jobs, cancellation, extraction and the S3 location panel. S3 panel tests
cover validation, optional profile and region parsing, a cold archive error,
and browsing an archive and detached index through the loopback fixture. S3
job tests use the loopback upload fixture from
[`tests/support/upload.rs`](tests/support/upload.rs) to list `upload` and
`s3-pack` jobs together with local packing jobs, check confirmed and
estimated byte display, pause, resume and cancel through `UploadJobs`, and
report busy ownership conflicts and missing multipart uploads. S3 creation
tests check the estimate flow without S3 requests, profile and region
forwarding, storage-class selection, destination validation and client
errors, Standard archive opening, Deep Archive opening its `.ggi` index,
resumable creation through `UploadJobs`, and pause routing for an in-flight
S3 creation job. Restore tests use loopback S3 to check HEAD-only review,
explicit submission, loss of a response, expiry, mismatched indexes and
relaunch with a pinned version and multiple selected files. Run
`cargo test --frozen --manifest-path desktop/Cargo.toml restore_` from the
repository root. For a manual read-only check, choose **Restore…** from
an index and close the review without pressing **Request Restore**, which
can incur charges. For a platform check, also drop a folder from Finder and
cancel the destination picker; verify that the previous filter and
selection remain unchanged.

## HTTP workflow tests

The CLI enables HTTP by default. The application library opts in via
`--features http`. Run the following tests with the dependency cache
populated. They start loopback HTTP servers and require no external service.

```sh
cargo test --frozen -p gaga-app --features http --test http
cargo test --frozen -p gaga-cli --test http
cargo test --frozen --workspace --no-default-features
```

Use `cargo build --frozen -p gaga-cli --no-default-features` for a local-only
binary. Keep transport and TLS dependencies outside `gaga-core`.

## S3 workflow tests

The CLI enables S3 and HTTP independently by default. The application
library exposes them as opt-in features. Exercise the S3 adapter and
both single-transport CLI builds with the following commands.

```sh
cargo test --frozen -p gaga-app --features s3 --test s3
cargo test --frozen -p gaga-cli --test s3
cargo test --frozen --workspace --test upload
cargo check --frozen -p gaga-cli --no-default-features --features http
cargo check --frozen -p gaga-cli --no-default-features --features s3
```

The [loopback fixture](tests/support/s3.rs) checks request ranges,
credential scope, version IDs and conditional headers. It does not verify
the cryptographic signature. Tests use generated profiles and simulated
sessions in isolated subprocesses or inject test clients. Keep AWS service
endpoints, metadata endpoints and credential caches isolated from developer
settings. Never print SDK errors, request authorization headers or tokens.

Setup tests check the expected owner, region, one-key listing and exact
confirmation before bucket creation. Simulate permission failures, changes
between inspection and approval, cancellation and a lost response on the
loopback service. These checks do not evaluate IAM policies.

Restore tests use the same loopback fixture. Check that previews and status
send only HEAD, an explicit request sends at most one restore POST, and
a later process can extract with refreshed credentials. Tests cover
both versioned and unversioned keys without real AWS requests.

The [multipart endpoint](tests/support/upload.rs) reconstructs uploaded
objects and validates part checksums, completion order and conditions.
It can return `SlowDown` and `ExpiredToken`. A loopback container credentials
endpoint supplies different role credentials to successive CLI processes.
These tests use the AWS SDK without contacting AWS.
Run the 2 TiB buffer simulation with
`cargo test -p gaga-app --features s3 --lib limits_and_two_tib_spool -- --nocapture`.

The ignored live test incurs AWS charges. Only run it with an explicitly
selected disposable private bucket. It creates a new random name under
`gaga-tests/` and leaves a tiny Deep Archive object and Standard index
for inspection. Plan for storage and early deletion charges. Use normal
SDK credentials and set `GAGA_TEST_BUCKET` to the bucket name before running
`cargo test -p gaga-app --features s3 --test upload live_s3_storage_classes_and_collision -- --ignored --nocapture`.

## Format tests

Use `cargo test --frozen -p gaga-core` to exercise the
[Appendix D cases](docs/format-v1.md#appendix-d-binary-conformance-tests).
The harness reads the [manifest](tests/vectors/manifest.json), checks
fixture hashes, compares entries and decoded files, and asserts the error
categories of invalid inputs. A recording source tests range selection,
partial reads and a virtual index with only its footer in memory.

The writer tests reproduce all Store-only fixtures byte for byte using
the fixture UUIDs and page breaks. For compressed files, compare decoded
bytes and verify the complete archive. See the [streaming measurements](plan/03-writer.md#streaming-measurements).

Change the generator before updating vectors. Run it without `--check`
to regenerate the files and review the manifest and binary changes together.

## License of contributions

By submitting a contribution, you agree to license it under the same
[BSD Zero Clause License](LICENSE) as the rest of the project.
