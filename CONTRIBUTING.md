# Developing Gagarchive

For the libraries and CLI, use Rust 1.94.1 or newer with Cargo, rustfmt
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

## Prepare the CLI and Rust release

Start from a clean Git checkout of the candidate. Run the checks above,
then use Python 3.12+ on each native build host.

```sh
rustfmt --edition 2024 --check --config skip_children=true release/*.rs
python3 -B -m unittest -b release.test_package
python3 release/package.py
```

On Linux this builds the release. On macOS the command above runs the same
checks locally and writes a `-preview.tar.gz` into `target/preview/<version>/<host>/`.
Keep previews private. Only the explicit signing command below submits code to Apple.

The [packager](release/package.py) takes the version from Cargo. It reads
the current contents of tracked Rust, test, documentation and plan files,
adds the release harness, then builds from the extracted source archive.
It collects license files from the locked Cargo dependencies, including
build and test dependencies. The upstream workspace notices for
[simd](https://github.com/Nugine/simd/blob/d74c030d9dc4f3cae02146d1f497ff62726ef09a/LICENSE)
and [objc2](https://github.com/madsmtm/objc2/blob/d7d2fa23ceaa5e6096c923b081040e5d81b3b9df/LICENSE.md)
are kept in `release/licenses/` because those crates omit them. Review the
notices when upgrading dependencies.

The extracted CLI and a standalone Rust consumer must pass the
[recovery checks](docs/release.md#local-qualification-record) before the
tarballs and SHA256SUMS are copied into `target/dist/<version>/<host>/`.
Set TMPDIR for the disposable test trees. Allow 1 GiB in addition to Cargo
build space. Compare source checksums across hosts. Keep the host manifests
separate. Preserve the released specification, vectors and matching reader
when changing the format.

Manual dispatch of the Rust and format vectors workflow runs the packager
on the Linux x64 runner and uploads a CI artifact. Publication and the
[paid AWS check](docs/release.md#live-aws-check) are separate steps.

### Installer

The [install script](install.sh) reads the version from the `SHA256SUMS` file
of the latest GitHub release. Every release marked as latest must therefore
contain the `gaga-cli` tarballs for all hosts and one `SHA256SUMS` that merges
the host manifests. Users get the script from `main`, so a change takes effect
as soon as it is pushed.

The tests serve made-up releases over loopback and replace `uname`, `codesign`
and other system tools. They need no network.

```sh
python3 -B -m unittest -b release.test_install
```

### Sign and notarize a macOS release

Use a trusted Mac with Xcode, a valid Developer ID Application identity
and its private key. Check the selected developer tools and identities
with `xcrun --find notarytool` and `security find-identity -v -p codesigning`.
Signing needs access to Apple's timestamp server. The release command
uploads the signed CLI to Apple. Keep signing keys on the Mac.

If needed, create a Keychain profile once using the interactive prompts.
Use an app-specific password when prompted for Apple Account credentials.
Keep secrets out of shell arguments, the checkout and CI logs.

```sh
xcrun notarytool store-credentials gagarchive
```

Run the release command from the repository root. Substitute an existing
profile name if appropriate. With multiple Developer ID Application
identities, append `--sign-identity SHA1` using the exact fingerprint from
the identity listing.

```sh
python3 release/package.py --notary-profile gagarchive
```

The packager signs a copy of the stripped CLI with Hardened Runtime, a
secure timestamp and the identifier `io.github.alxgsv.gagarchive.gaga`.
It verifies the signature, qualifies the extracted package, then sends
only that CLI in a temporary ZIP. It prints the submission ID and log
issues. The package must receive `Accepted` and pass the online ticket
check before the tarballs and checksums reach `target/dist/`. There is no
unsigned fallback. On failure, any older files in that directory belong
to a previous run. Publish only the output of a successful run.

To inspect a submission, use
`xcrun notarytool log SUBMISSION_ID --keychain-profile gagarchive`.
See Apple's [code signing](https://developer.apple.com/documentation/xcode/creating-distribution-signed-code-for-the-mac/)
and [notarization](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)
guides.

### Package the desktop app

On an Apple Silicon Mac with the Rust version of the
[desktop preview](#desktop-preview), run its tests, then build the app.

```sh
python3 release/desktop.py
python3 release/desktop.py --notary-profile gagarchive
```

The first command writes a private preview with an ad hoc signature into
`target/preview/<version>/desktop/`. The second signs and notarizes both
`Gagarchive.app` and its disk image, staples the tickets and writes into
`target/dist/`. The [packager](release/desktop.py) collects dependency
licenses into the app and stops if one is missing. Before publishing, open
the app from the disk image, browse an archive and extract from it.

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
- [gaga-cli](crates/gaga-cli/src/main.rs) builds the [local CLI](docs/cli.md#local-cli).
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
page and handles input in Rust. [Shared styles](desktop/src/view/style.rs)
define the palette and the dialog, card and button helpers every panel uses.
GPUI Kit bundles only some icons and draws nothing for the rest, so add any
others to [the asset list](desktop/src/assets.rs). The
[application menu](desktop/src/menu.rs) shares actions with keyboard
shortcuts. On macOS, [AppKit](desktop/src/macos.rs) supplies file type icons
and the accent color, which marks focus, selection and switches. Icon lookups
use the extension or folder type and never access an entry on disk.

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
[desktop walkthrough](desktop/README.md#desktop-preview).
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
and browsing an archive and detached index through the loopback fixture.
The S3 folder tests check page navigation, cancellation, literal Unicode
keys and HEAD-only restore review. Saved location tests use a private test
directory and check persistence across windows, stale writes, removal and
invalidation of transfer estimates. The [AWS setup wizard](desktop/src/setup.rs)
tests use loopback STS and S3 to check read-only inspection, exact confirmation,
a changed identity, concurrent creation, cancellation and a lost response.
Run `cargo test --frozen --manifest-path desktop/Cargo.toml aws_setup`
from the repository root.

S3 job tests use the loopback upload fixture from
[`tests/support/upload.rs`](tests/support/upload.rs) to list `upload` and
`s3-pack` jobs together with local packing jobs, check confirmed and
estimated byte display, pause, resume and cancel through `UploadJobs`, and
report busy ownership conflicts and missing multipart uploads. S3 creation
tests check the estimate flow without S3 requests, profile and region
forwarding, storage-class selection, destination validation and client
errors, Standard archive opening, Deep Archive opening its `.ggi` index,
resumable creation through `UploadJobs`, and pause routing for an in-flight
S3 creation job. Upload tests exercise the file picker and the open archive
action, compare the uploaded archive and index byte for byte, and replace
the reviewed file before starting both one-shot and resumable transfers.
Restore tests use loopback S3 to check HEAD-only review,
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
The generator uses only the Python standard library.

## Python bindings

[python](python/README.md) is a separate Cargo workspace with its own
lockfile, so building the Rust crates needs no Python. It produces two wheels
from one crate. `gagarchive` has the default features. `gagarchive-s3`, defined
in [python/s3](python/s3/pyproject.toml), adds S3 and replaces the native
module of the first one when both are installed. Their versions come from
`python/Cargo.toml`. Update the pins in both `pyproject.toml` files with it.

The bindings add no operations of their own. Change `gaga-core` or `gaga-app`
first, then bind the result. Update the
[type stubs](python/gagarchive/_native.pyi) with every change.

Run these commands from `python/`. The tests use the installed wheel, a small
[Rust helper](python/interop/src/main.rs) and the loopback fixtures above.
They refuse to run against the source directory or with `gaga` on `PATH`.

```sh
python3 -m venv .venv
.venv/bin/pip install maturin mypy pytest
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p gaga-python --features s3 -- -D warnings
.venv/bin/maturin build --locked --out dist
(cd s3 && ../.venv/bin/maturin build --locked --out ../dist)
cargo build --locked -p gaga-python-interop
.venv/bin/pip install --force-reinstall dist/*.whl
.venv/bin/mypy
.venv/bin/stubtest gagarchive
.venv/bin/pytest
```

Tests of S3 are skipped without `gagarchive-s3`. Run `pytest` in an
environment with only `gagarchive` as well. It also runs the code in the
[README](python/README.md) and the [example](python/examples/write.py).

Keep shared dependencies in step with the root lockfile. A packing job
resumes only with the Zstandard version that started it. Compare release
builds with the [benchmark](python/tests/bench.py), which reports the
[overhead](plan/13-python.md#overhead).

## TypeScript bindings

[typescript](typescript/README.md) is a separate Cargo and npm workspace with
its own lockfiles, so building the Rust crates needs no Node.js. It produces
three packages. `gagarchive` has the default features. `gagarchive-s3` adds S3
and replaces the native module of the first one when both are installed in
exactly the same version. `gagarchive-browser` holds the reader of `gaga-core`
as WebAssembly. Their versions appear in `typescript/Cargo.toml` and in every
`package.json`. A test compares them.

The bindings add no operations of their own. Change `gaga-core` or `gaga-app`
first, then bind the result.

- [crates/common](typescript/crates/common/src/lib.rs) connects callbacks of
  JavaScript to the reader. The [native](typescript/crates/native/src/lib.rs)
  and the [WebAssembly](typescript/crates/wasm/src/lib.rs) modules use it.
- [src/shared](typescript/src/shared/index.ts) is the reader and the Fetch
  adapter of both platforms. Keep Node.js out of it and out of `src/browser`.
- The build generates
  [binding.d.ts](typescript/src/node/binding.d.ts) from the native module, and
  the compiler checks `src/node` against it. Commit its changes.

The browser package needs Clang and `llvm-ar` with WebAssembly support, because
Zstandard is C code. The tools of Xcode lack it. On macOS run
`brew install llvm`. Install the Rust target with
`rustup target add wasm32-unknown-unknown`. With a Rust that does not come from
rustup, the build compiles the standard library itself and also needs
`wasm-ld` from `brew install lld`.

Run these commands from `typescript/` with Node.js 22.18 or newer and Chrome.

```sh
npm ci
node scripts/lint.ts
node scripts/build.ts
node scripts/test.ts base
node scripts/test.ts s3
```

`scripts/test.ts` installs the packed packages into `tests/` and checks that
they are the fresh build. It then compiles strict consumers and runs the tests,
including the examples of the [README](typescript/README.md). They use the Rust
helper of the Python bindings and the loopback fixtures above, and refuse to
run with `gaga` on `PATH`. While you work, build only what changed, as in
`node scripts/build.ts types`, which only compiles TypeScript, or
`node scripts/build.ts node --debug`.

The [portable cases](typescript/tests/suite/format.ts) run against the native
module, against WebAssembly in Node.js and in Chrome.

## Ruby bindings

[ruby](ruby/README.md) is a separate Cargo workspace with its own lockfile, so
building the Rust crates needs no Ruby. It produces two gems from one crate.
`gagarchive` has the default features. `gagarchive-s3`, defined in
[ruby/s3](ruby/s3/gagarchive-s3.gemspec), adds S3 and replaces the native
module of the first one when both are installed in exactly the same version.
The version appears in `ruby/Cargo.toml`, `lib/gagarchive/version.rb` and
`s3/lib/gagarchive_s3.rb`. A test compares them.

The bindings add no operations of their own. Change `gaga-core` or `gaga-app`
first, then bind the result. Update the [signatures](ruby/sig/gagarchive.rbs)
with every change.

An exception in Ruby skips the rest of a C or Rust function. Therefore native
code never calls Ruby code. It returns a request, such as "read 64 KiB at this
offset", and the [Ruby part](ruby/lib/gagarchive/backend.rb) answers it.

- [session.rs](ruby/ext/src/session.rs) runs short operations on the calling
  thread without the VM lock. [task.rs](ruby/ext/src/task.rs) runs the
  Application API on native threads.
- [gvl.rs](ruby/ext/src/gvl.rs) is the only module with unsafe code. Wait and
  compute only through it, because it lets Ruby interrupt the work.
- [fork.rs](ruby/ext/src/fork.rs) ties handles to their process. Check it
  before taking a lock that a thread of the parent may have held.

Building needs libclang. On macOS set
`LIBCLANG_PATH=$(brew --prefix llvm)/lib` if it is not found. Run these
commands from `ruby/` with the Ruby to build for. They need only gems that
come with Ruby.

```sh
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p gaga-ruby --features s3 -- -D warnings
rake rbs
rake test:base
rake test:s3
rake test:types
```

Each task builds the gems, installs them into `tests/gems` and checks that they
contain the fresh build. The tests refuse to run against the source directory
or with `gaga` on `PATH`. They use the Rust helper of the Python bindings and
the loopback fixtures above. `rake test:types` compares the signatures with
every call that the tests make. `TEST=tests/test_app.rb` selects a file,
`TESTOPTS="-n /pack/"` selects tests and `PROFILE=dev` builds faster.

Keep shared dependencies in step with the root lockfile. A packing job
resumes only with the Zstandard version that started it. Compare release
builds with the [benchmark](ruby/tests/bench.rb), which reports the
[overhead](plan/17-ruby.md#overhead).

## License of contributions

By submitting a contribution, you agree to license it under the same
[BSD Zero Clause License](LICENSE) as the rest of the project.
