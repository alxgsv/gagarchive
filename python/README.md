# Gagarchive for Python

**Experimental.** Read and write [Gagarchive](../README.md) files and pack
directories from Python 3.10+ on macOS and Linux. An optional package adds
resumable S3 uploads. Both contain the Rust libraries. They neither need nor
start the `gaga` command.

| Module | Purpose |
| --- | --- |
| `gagarchive` | Format API. Read and write archives through paths, bytes and file objects. |
| `gagarchive.app` | Application API. Pack, list, verify and extract directories. Run local jobs. |
| `gagarchive.s3` | Amazon S3 reads, uploads, jobs and restores. Needs `gagarchive[s3]`. |

Local use reads no AWS settings. The [type stubs](gagarchive/_native.pyi)
list every function and argument.

## Install from source

The packages are not on PyPI yet. Building needs Rust 1.91+ and a C toolchain.
Run one of these commands from the repository root.

```sh
pip install ./python              # Local files and HTTP
pip install ./python ./python/s3  # The same with Amazon S3
```

Once published, the second one becomes `pip install "gagarchive[s3]"`. The
S3 support is a separate package, `gagarchive-s3`, because the AWS SDK makes
up more than half of its size. Both packages must have the same version.
Without it, or with another version, `gagarchive.s3` raises `ImportError` and
everything else keeps working.

To leave out HTTP as well, build `./python` alone with
`--config-settings=build-args="--no-default-features"`.

## Write an archive

Add entries in order. Sort complete paths by UTF-8 bytes, which is how Python
sorts `str`, and add each parent directory before its contents.

```python
import io
import gagarchive as ga

archive, index = io.BytesIO(), io.BytesIO()
with ga.Writer(archive, index) as writer:
    writer.add_directory("notes")
    writer.add_file("notes/a.txt", b"abc", codec="store", mtime_ns=1_700_000_000_123_456_789)
    writer.add_file("notes/b.txt", io.BytesIO(b"from a stream"))
print(writer.info.archive_id, writer.info.archive_size)
```

The [complete example](examples/write.py) builds an archive from a `dict` and
reads it back. Outputs can be paths or objects with a `write` method, such
as a pipe or a socket file. They are never read or rewound.

- A clean exit from the `with` block finishes the archive. An exception
  abandons it, and so does `close()` without `finish()`.
- A path is written to a private file in the same directory and appears only
  when complete. Existing files are never replaced. With an index, the
  archive appears first.
- Bytes already sent to a file object stay there after a failure. Discard them.
- An entry that fails halfway cannot be skipped. Later calls fail, and the
  archive cannot be finished.
- The index under construction uses up to 16 MiB of memory, then unnamed
  temporary files in `TMPDIR`.

## Read an archive

```python
with ga.open_archive(archive, index) as reader:
    entry = reader.lookup("notes/a.txt")
    print(entry.original_size, entry.mode, entry.mtime_ns)
    data = reader.read("notes/a.txt")
    with reader.open("notes/b.txt") as stream:
        first = stream.read(4)
    for entry in reader.entries("notes"):
        print(entry.path, entry.is_dir())
```

`mode` and `mtime_ns` are `None` when the archive does not record them. Paths
keep their exact spelling. Use `open_index` to browse a detached `.ggi` and
`verify()` to check a complete archive.

A digest is known to match only at the end of a file. `read()` returns
nothing on a mismatch. `open()` raises instead of delivering the end of the
file, so reaching the end of the stream means the file is intact.
`read_to(path, file)` may have written all bytes before it raises. Keep its
output provisional until it returns.

To limit memory on untrusted archives, pass `max_output_bytes`,
`max_root_bytes` and `max_directory_bytes` to `open_archive`.

### Ownership

- `open_archive` opens and closes paths itself. It borrows file objects and
  never closes them.
- A source object stays referenced until the reader and every iterator and
  stream made from it are closed or collected. Do not change the file, or use
  the same file object elsewhere, during that time.
- Iterators and streams keep working after `reader.close()`. Close them to
  release the source.
- Closing is optional but prompt. Without it, resources are released when
  Python collects the handle. A collected `Writer` abandons its output.

### Copies, callbacks and threads

| Source or sink | Cost |
| --- | --- |
| Path | No Python code runs during reads and writes. |
| `bytes` | Used in place. |
| `bytearray`, `memoryview` | Copied once when passed in. |
| File object | One copy per block. Archives are read with `seek` and `read` in blocks of up to 64 KiB. Writer input and all output use up to 256 KiB. |

Native work runs without the GIL, so other threads continue. It takes the
GIL only to call a file object. `Reader` can be shared between threads.
Calls to one file object never overlap. Open a path to read in parallel.

A readable source needs `read(size)`, `seek` and `tell`. The writer's input
needs only `read(size)`. Short reads are fine. An empty result ends the input.
`write(data)` must return the number of bytes it accepted.

`entries()` fetches 1,000 entries at a time. Set `batch_size`, or call
`next_batch()` to receive a list.

Ctrl+C stops native work between blocks of at most 64 KiB.

## Work with directories

One call passes the whole request to Rust. Existing files are not replaced,
and extraction cannot leave the destination.

```python
from gagarchive import app

report = app.pack("photos", "photos.gga", index=True)
print(report.entries, "entries")
selection = app.Selection(["2024/**/*.jpg", "cover.jpg"])
for entry in app.list_entries("photos.ggi", selection):
    print(entry.path)
app.extract("photos.gga", "restored", selection)
app.verify("photos.gga")
```

A `Selection` works the same for listing and extraction and follows the
[CLI pattern rules](../README.md#selecting-entries). Use
`Selection.literal(paths)` for names that contain glob characters.
`Source.http(url)` reads an archive over HTTP(S).

### Progress and cancellation

```python
token = app.CancellationToken()


def show(progress: app.Progress) -> None:
    print(progress.completed_entries, progress.input_bytes)


app.verify("photos.gga", progress=show, cancel=token)
```

Operations run on a native thread while the caller waits. The callback runs
on the calling thread at most every 50 ms and once at the end. It gets the
latest totals and can skip intermediate values. Call `token.cancel()` from
any thread to stop with `CancelledError`. A token cannot be reused after that.

Ctrl+C or an exception in the callback also cancels the operation and the
token. The original exception is raised once the operation has stopped. If it
arrives with the final update, the output already exists.

Calls that only read do not wait for a server that has stopped answering:
`Source.http()`, `verify()`, `list_entries()` and the read-only methods of
`S3Client`. Their thread ends in the background. Calls that write return only
after they have cleaned up. Extraction over HTTP can take as long as the
`timeout` of the source, 30 seconds by default, and again for each retry.

### Processes that fork

Local operations work on both sides of `os.fork()`. Do not continue an
iterator from `list_entries()` or a stream from `Reader.open()` in the other
process, open it again there. Use S3 for the first time after the fork: a
child cannot rely on it once the parent has used it.

### Resume local packing

```python
jobs = app.PackJobs("jobs")
job = jobs.create("photos", "large.gga")
print(job.id)
job.resume(progress=show)
```

After an interruption, even in another process, continue with
`app.PackJobs("jobs").open(id).resume()`. Keep the jobs directory outside the
input. `pause()` asks a running worker to stop, `cancel()` discards an idle
job and `status()` shows its [phase](../README.md#resumable-job-states).
Collecting a handle does not affect the job. The CLI can use the same
directory through `--jobs-dir`.

## Amazon S3

You do not need this module just to read an archive from S3. `open_archive`
accepts any object with `read`, `seek` and `tell`, including one backed by
your own S3 client. Use `gagarchive.s3` to pack a directory straight to S3,
resume after a failure, pin object versions and restore from cold storage.

Each `S3Client` resolves its own profile, region and credentials through the
standard AWS chain and keeps its own cache. See the
[AWS setup guide](../docs/aws-setup.md) for the bucket and permissions.

Create a new `S3Client` after `os.fork()`. In the child, a client of the
parent and the sources opened with it raise `UnsupportedError`, and iterators
started in the parent cannot continue. On macOS start processes with `spawn`
instead, because the system can stop a forked child.

```python
from gagarchive import s3

client = s3.S3Client(profile="backup", region="eu-west-1")
jobs = s3.UploadJobs("upload-jobs")
job = jobs.create_pack(client, "photos", "s3://my-archive/archives/photos.gga")
print(job.id)
try:
    job.resume(client)
except s3.ExpiredSessionError:
    print("Run aws sso login, create a new S3Client and call job.resume again")
```

Reopen the job in any process with `s3.UploadJobs("upload-jobs").open(id)`.
The journal stores the profile and region but no credentials. Confirmed parts
are not sent again. `create_upload` sends an existing archive, and
`client.pack` runs a one-shot transfer with a plan to review first.

Archives use Deep Archive by default, where reads need a
[restore](../README.md#find-and-restore-a-file). Restores belong to an archive
and its version. They depend on neither a selection nor a local job.

```python
uri = "s3://my-archive/archives/photos.gga"
plan = client.plan_restore(uri, tier="bulk", days=3)
version = plan.before.object.version_id
print(plan.action, plan.restore_bytes)
```

`plan_restore` only reads the object's status. `client.restore(uri,
version_id=version, tier="bulk", days=3)` submits the request and can incur
AWS charges. Poll `client.restore_status(uri, version_id=version)` until
`available` is true, then read through the Application API.

```python
source = client.open(uri, version_id=version)
app.extract(source, "restored-from-s3", selection)
```

Creating buckets and searching across archives are not available in Python.

## Errors

Every failure of the library derives from `GagaError`. Exceptions raised by
your file objects and callbacks pass through unchanged. Invalid argument
types and values raise `TypeError` and `ValueError`.

| Exception | Meaning |
| --- | --- |
| `NotFoundError` | The path is not in the archive. |
| `UnavailableError` | A read or write failed or was too short. `errno` is set for local files. |
| `MalformedError`, `IntegrityError` | Invalid bytes, or a digest that does not match. |
| `UnsupportedError`, `ResourceLimitError` | Not supported, or over a limit or the free disk space. |
| `AlreadyExistsError`, `SourceChangedError` | A destination exists, or an input changed while in use. |
| `CancelledError` | Stopped by a token or a pause. Jobs stay resumable. |
| `s3.ExpiredSessionError`, `s3.CredentialsError` | Renew or configure credentials and create a new client. |
| `s3.AccessDeniedError`, `s3.MissingRegionError` | Fix the permissions or the region. |
| `s3.RestoreRequiredError` | Restore the archive before reading it. |

`kind` is a stable name for the category. When a job refuses an operation,
`reason` is a value such as `"busy"` or `"cancelled"`. Messages leave out
paths, URLs and AWS diagnostics, so they are safe to log.
