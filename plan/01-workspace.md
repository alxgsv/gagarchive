# 01. Define the library APIs and set up the Rust workspace

**Outcome.** A contributor can build the Rust workspace and run the existing
[format v1](../docs/format-v1.md) fixtures without an AWS account.

The first user is a technically comfortable individual archiving personal
files. The main scenario is packing a directory larger than the free space
on the local disk, browsing it offline, and later retrieving one file by path.
The same commands should work unattended on a machine with an AWS role.

## Library First

Implement each operation in a public Rust library and test it from a caller
outside the crate before wiring it into a command or a screen. An embedding
application can use either API directly, with no installed `gaga` executable.

| Public API | Responsibility | Example caller |
| --- | --- | --- |
| Format API (`gaga-core`) | Read, write, and validate v1 bytes. Expose entries, paths, index lookups, codecs, and streaming verification. | A service writing generated files to an archive in memory |
| Application API (`gaga-app`) | Turn paths, sources, and options into operations. Own discovery, packing directories, safe extraction, uploads, restore, jobs, and catalogs. | A backup program resuming a directory upload by job ID |

```text
Rust CLI and desktop ────────────► gaga-app ─────► gaga-core
Bindings ───────────────────────► either public API
Browser reader ─────────────────► gaga-core via WebAssembly
```

The Format API accepts byte sources, sequential sinks, and caller-provided
index storage. A caller can use it entirely in memory. Storage adapters
implement these interfaces. The Application API selects adapters, manages
resources, and applies user policy. Keep cloud and persistent services
optional so local use does not require AWS configuration or a database.

Each client owns its presentation. The Rust CLI parses arguments, prompts,
renders results and progress, maps signals to requests, and chooses exit
codes. The desktop app owns its dialogs and views. Bindings translate types,
errors, and lifetimes. Shared behavior lives in the two libraries.

## Delivery order

Step numbers are stable identifiers. The tables give the delivery order.
The first release ships the Rust libraries and CLI. It supports recovery
from an archive URI and optional index with no local search catalog.

### First release

| Step | Result |
| --- | --- |
| 01 | Library contracts, workspace, and fixture harness |
| [02](02-reader.md) | Format API for archives and standalone indexes |
| [03](03-writer.md) | Format API for sequential writing |
| [04](04-local-cli.md) | Local Application API and its Rust CLI client |
| [05](05-http.md) | Read a remote archive with HTTP byte ranges |
| [06](06-aws-access.md) | Access S3 using a profile or a workload role |
| [07](07-direct-s3.md) | Pack straight to S3 and publish the external index |
| [08](08-resumability.md) | Resume interrupted local and S3 jobs |
| [09](09-restore.md) | Restore an S3 archive and select files with paths or globs |
| [11](11-onboarding.md) | Set up a personal S3 archive using explicit bucket and prefix settings |
| [15](15-release.md) | Qualify and ship `gaga`, `gaga-core` and `gaga-app` |

### After the first release

| Step | Result |
| --- | --- |
| [16](16-agent-cli.md) | Let agents discover CLI capabilities, preview actions and recover interrupted work |
| [12](12-desktop.md) | Browse individual archives and indexes in a desktop app |
| [10](10-catalog.md) | Add optional cross-archive search with a rebuildable local catalog |
| [13](13-python.md) | Bind both APIs for Python |
| [14](14-typescript.md) | Bind both APIs for Node.js and the reader for browsers |
| [17](17-ruby.md) | Bind both APIs for Ruby |

Reuse the release checks in [15](15-release.md) for each later artifact.

## Work

- [x] Create `gaga-core`, `gaga-app`, and `gaga-cli` (binary `gaga`) in one
  Cargo workspace. Keep dependencies pointing toward the format crate.
  Add adapters and bindings in their own steps.
- [x] Define input options, typed results, and error contracts for both
  libraries. The Application API accepts explicit configuration and exposes
  progress and cancellation for long operations. Libraries never prompt,
  print to the terminal, or exit the host process.
- [x] Define the shared error categories in §6.4. Preserve the underlying
  cause and operation context without exposing credentials.
- [x] Load [the manifest](../tests/vectors/manifest.json) in tests. Decode
  paths from hex, keep 64-bit values exact, and expose a fake byte source
  that records requests and can simulate short reads and large objects.
- [x] Add CI for formatting, linting, workspace tests, and
  `python3 tests/generate_vectors.py --check`. Keep real cloud tests opt-in.

## Acceptance

- A clean checkout builds and runs the test harness offline after dependency
  installation. The harness discovers both valid and invalid fixture sets.
- CI builds `gaga-core` independently and checks its dependency tree for
  accidental AWS, SQLite, terminal, desktop, or language runtime dependencies.
  A separate integration test target imports only the public Rust APIs.
- An altered fixture fails the reproducibility check. A virtual oversized
  index test never allocates a buffer proportional to the virtual object.
- Record the compiler baseline and local test commands in the
  [contributor docs](../CONTRIBUTING.md).
