# Developing Gagarchive

Use Rust 1.91.0 or newer with Cargo, rustfmt and Clippy, plus Python 3.10+
for the independent [fixture generator](tests/generate_vectors.py).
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
```

## Library boundaries

Follow the [implementation plan](plan/01-workspace.md). Add public library
tests before connecting an operation to a CLI command or UI.

- [gaga-core](crates/gaga-core/src/lib.rs) handles v1 bytes. The current
  dependency tree contains only the crate itself outside tests. When adding
  format dependencies, update the CI check to allow the reviewed crates.
  Keep cloud SDKs, databases, terminal tools and language runtimes outside
  this library.
- [gaga-app](crates/gaga-app/src/lib.rs) owns operation policy, progress and
  cancellation. The [public API tests](crates/gaga-app/tests/public_api.rs)
  exercise both libraries from an external caller. Error sources may contain
  sensitive details. Keep them out of logs and user-visible diagnostics.
- [gaga-cli](crates/gaga-cli/src/main.rs) builds the `gaga` binary. Only
  `cargo run --frozen -p gaga-cli -- --version` is available at this stage.

## Format tests

Use `cargo test --frozen -p gaga-core --test vectors` for the
[manifest](tests/vectors/manifest.json) and footer tests. The harness checks
fixture hashes, decodes expected metadata, and simulates partial reads and
a virtual index with only its footer in memory. Full reader validation of
the [Appendix D cases](docs/format-v1.md#appendix-d-binary-conformance-tests)
belongs to [step 02](plan/02-reader.md).

Change the generator before updating vectors. Run it without `--check`
to regenerate the files and review the manifest and binary changes together.
