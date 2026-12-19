# Developing Gagarchive

Use Rust 1.91.0 or newer with Cargo, rustfmt and Clippy, plus Python 3.10+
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

The [Tauri project](desktop/Cargo.toml) has its own workspace and lockfile
so headless builds can run without a webview toolchain. The frontend is
bundled from [static files](desktop/ui) with no Node build step. On macOS
with Xcode, run these commands after the workspace tests.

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
extraction. For a manual check, follow the [desktop walkthrough](README.md#desktop-preview).
Filter for `Фото/🪿` in both fixtures. The detached index should allow
browsing only. Extract from the archive into a fresh directory, then repeat
and check that the original file remains intact.

The [UI regression tests](desktop/tests/app.test.cjs) run the shipped
frontend in headless Chrome. They control the order of Tauri replies and
events to exercise cancellation, focus, filtering and IME composition.
With Node.js 20+ and Chrome installed, run these commands from the
repository root. Set `CHROME_PATH` to use another Chromium executable.

```sh
cd desktop/tests
npm ci --ignore-scripts
npm test
```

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
