# Gagarchive for Ruby

**Experimental.** Read and write [Gagarchive](../README.md) files and pack
directories from Ruby 3.3+ on macOS and Linux. So far only macOS on arm64 with
Ruby 3.4 has been tested. An optional gem adds resumable S3 uploads. Both
contain the Rust libraries. They neither need nor start the `gaga` command.

| Module | Purpose |
| --- | --- |
| `Gagarchive` | Format API. Read and write archives through paths, strings and IO objects. |
| `Gagarchive::App` | Application API. Pack, list, verify and extract directories. Run local jobs. |
| `Gagarchive::S3` | Amazon S3 reads, uploads, jobs and restores. Needs `gagarchive-s3`. |

Local use reads no AWS settings. The [signatures](sig/gagarchive.rbs) list
every method and argument.

## Install from source

The gems are not on RubyGems.org yet. Building needs Rust 1.94.1+, a C toolchain
and libclang. On Linux install `libclang-dev`. Run these commands from this
directory.

```sh
rake build
gem install --local pkg/gagarchive.gem pkg/gagarchive-s3.gem
```

Leave out the second gem unless you need Amazon S3. It is separate because the
AWS SDK makes up more than half of its size. Both must have the same version.
Without it, or with another version, `require "gagarchive/s3"` raises
`LoadError` and everything else keeps working. A built gem fits the minor
version of Ruby that ran `rake`.

With Bundler, list both in the `Gemfile`:

```text
gem "gagarchive"
gem "gagarchive-s3" # Only for Amazon S3
```

## Write an archive

Add entries in order. Sort complete paths by UTF-8 bytes, which is how Ruby
sorts UTF-8 strings, and add each parent directory before its contents.

```ruby
require "gagarchive"
require "stringio"

archive = StringIO.new("".b)
index = StringIO.new("".b)
info = Gagarchive::Writer.open(archive, index: index) do |writer|
  writer.add_directory("notes")
  writer.add_file("notes/a.txt", "abc", codec: :store, mtime_ns: 1_700_000_000_123_456_789)
  writer.add_file("notes/b.txt", StringIO.new("from a stream"))
end
puts info.archive_id, info.archive_size
```

The [complete example](examples/write.rb) builds an archive from a `Hash` and
reads it back. Outputs can be paths or objects with a `write` method, such as a
pipe or a socket. They are never read or rewound.

- The archive is finished when the block runs to its end. An exception,
  `break`, `return` or `throw` abandons it, and so does `close` without
  `finish`.
- A path is written to a private file in the same directory and appears only
  when complete. Existing files are never replaced. With an index, the archive
  appears first.
- Bytes already sent to an IO object stay there after a failure. Discard them.
- An entry that fails halfway cannot be skipped. Later calls fail, and the
  archive cannot be finished.
- The index under construction uses up to 16 MiB of memory, then unnamed
  temporary files in `TMPDIR`.

## Read an archive

```ruby
Gagarchive.open(archive, index: index) do |reader|
  entry = reader.lookup("notes/a.txt")
  puts entry.original_size, entry.mode.inspect, entry.mtime
  data = reader.read("notes/a.txt")
  first = reader.open("notes/b.txt") { |stream| stream.read(4) }
  reader.entries("notes").each { |item| puts item.path if item.file? }
  puts data, first
end
```

A `String` is always a path. Wrap contents in `StringIO` or, to let native code
read them without calling Ruby, in `Gagarchive::Bytes.new(string)`.

`mode`, `mtime_ns` and `mtime` are `nil` when the archive does not record them.
File contents are binary strings. Paths are UTF-8 and keep their exact
spelling. Use `open_index` to browse a detached `.ggi` and `verify` to check a
complete archive.

A digest is known to match only at the end of a file. `read` returns nothing
on a mismatch. `open` and `each_chunk` raise instead of delivering the end of
the file, so reaching the end means the file is intact. `read_to(path, io)`
may have written data before it raises. Keep its output provisional until it
returns.

To limit memory on untrusted archives, pass `max_output_bytes`,
`max_root_bytes` and `max_directory_bytes` to `Gagarchive.open`.

### Ownership

- `Gagarchive.open` opens and closes paths itself. It borrows IO objects and
  never closes them.
- Do not change a file or use the same IO object elsewhere until the reader and
  every stream and enumeration made from it are closed or collected.
- Streams and enumerations that have started keep working after
  `reader.close`. Close them to release the source.
- Closing is optional but prompt. Without it, resources are released when Ruby
  collects the handle. A collected `Writer` abandons its output.
- `entries`, `each_chunk` and `App.list_entries` return an `Enumerator` without
  a block. Each use of it starts anew. Prefer a block to `next`, which keeps
  the position alive in a fiber until it is collected.

### Copies, IO objects and threads

| Source or sink | Cost |
| --- | --- |
| Path | No Ruby code runs during reads and writes. |
| `Gagarchive::Bytes` | Copied once when created. |
| IO object | Two copies per block. Archives are read with `seek` and `read` in blocks of up to 64 KiB. Writer input and all output use about 256 KiB. |

Native work runs without the VM lock, so other threads continue. A `Reader` can
be shared between threads. Calls to one IO object never overlap. Open a path to
read in parallel. A `Writer` refuses to be used by two threads at once, also
while it calls your IO objects. Only `close` is always possible and stops the
other thread.

A readable source needs `read(length)`, `seek` and `pos`. The writer's input
needs only `read(length)`. Short reads are fine. `nil` or an empty string ends
the input. `write(data)` must return the number of bytes it accepted.

Streams support `read`, `readpartial`, `gets`, `each_line`, `eof?` and more, so
`IO.copy_stream`, `Zlib::GzipReader` and similar code accept them.

Ctrl+C, `Thread#kill`, `Thread#raise` and `Timeout.timeout` stop native work
between blocks of at most 64 KiB. Requests to a server are covered
[below](#progress-and-cancellation). `Thread.handle_interrupt` works as usual.
The library does not support Ractors. With a fiber scheduler, an operation
blocks its whole thread.

## Work with directories

One call passes the whole request to Rust. Existing files are not replaced, and
extraction cannot leave the destination.

```ruby
app = Gagarchive::App
report = app.pack("photos", "photos.gga", index: true)
puts "#{report.entries} entries"
selection = app::Selection.new(["2024/**/*.jpg", "cover.jpg"])
app.list_entries("photos.ggi", selection) { |entry| puts entry.path }
app.extract("photos.gga", "restored", selection)
app.verify("photos.gga")
```

A `Selection` works the same for listing and extraction and follows the
[CLI pattern rules](../docs/cli.md#selecting-entries). Use
`Selection.literal(paths)` for names that contain glob characters.
`Source.http(url)` reads an archive over HTTP(S).

### Progress and cancellation

```ruby
token = app::CancellationToken.new
app.verify("photos.gga", cancel: token) do |progress|
  puts progress.completed_entries, progress.input_bytes
end
```

Operations run on a native thread while the caller waits. The block runs on the
calling thread at most every 50 ms and once at the end. It gets the latest
totals and can skip intermediate values. Call `token.cancel` from any thread to
stop with `CancelledError`. A token cannot be reused after that.

Ctrl+C, an exception or `break` in the block and a killed thread also cancel
the operation and the token. They take effect once the operation has stopped
and removed its temporary files. If they arrive with the final update, the
output already exists.

Over HTTP and S3, stopping can take until the request in progress is answered
or times out. HTTP requests time out after 30 seconds and are tried twice
unless you pass `timeout` and `retries` to `Source.http`. Operations that only
read, such as `verify`, `list_entries`, `Source.http` and `S3::Client#head`, do
not wait for that. Their native thread ends later on its own.

### Resume local packing

```ruby
jobs = app::PackJobs.new("jobs")
job = jobs.create("photos", "large.gga")
puts job.id
job.resume { |progress| puts progress.completed_entries }
```

After an interruption, even in another process, continue with
`PackJobs.new("jobs").open(id).resume`. Keep the jobs directory outside the
input. `pause` asks a running worker to stop, `cancel` discards an idle job and
`status` shows its [phase](../docs/cli.md#resumable-job-states). Collecting a
handle does not affect the job. The CLI can use the same directory through
`--jobs-dir`.

## Processes that fork

Puma in cluster mode, Unicorn and other servers fork after they have loaded the
application.

- Readers of paths and strings can be used in the parent and the child. For an
  IO object both would move the same position, so open it again.
- Writers, running operations, HTTP sources and S3 clients belong to the
  process that created them. In a child they raise `UnsupportedError`. They
  never touch the files of the parent.
- Create S3 clients after the fork, for example in `on_worker_boot`. If the
  parent has used S3, its children cannot, because the threads of the AWS SDK
  do not survive a fork.
- On macOS such a child also needs a parent that was started with
  `OBJC_DISABLE_INITIALIZE_FORK_SAFETY=YES`. Otherwise the system would stop it
  when it reads the system certificates.
- Do not fork while a job runs. The child inherits its lock, so the job stays
  busy until the child ends.

## Amazon S3

You do not need this gem just to read an archive from S3. `Gagarchive.open`
accepts any object with `read`, `seek` and `pos`, including one backed by your
own S3 client. Use `Gagarchive::S3` to pack a directory straight to S3, resume
after a failure, pin object versions and restore from cold storage.

Each `S3::Client` resolves its own profile, region and credentials through the
standard AWS chain and keeps its own cache. See the
[AWS setup guide](../docs/aws-setup.md) for the bucket and permissions.

```ruby
require "gagarchive/s3"

client = Gagarchive::S3::Client.new(profile: "backup", region: "eu-west-1")
jobs = Gagarchive::S3::UploadJobs.new("upload-jobs")
job = jobs.create_pack(client, "photos", "s3://my-archive/archives/photos.gga")
puts job.id
begin
  job.resume(client)
rescue Gagarchive::ExpiredSessionError
  puts "Run aws sso login, create a new S3::Client and call resume again"
end
```

Reopen the job in any process with `UploadJobs.new("upload-jobs").open(id)`.
The journal stores the profile and region but no credentials. Confirmed parts
are not sent again. `create_upload` sends an existing archive, and
`client.pack` runs a one-shot transfer with a plan to review first.

Archives use Deep Archive by default, where reads need a
[restore](../docs/s3.md#find-and-restore-a-file). Restores belong to an archive
and its version. They depend on neither a selection nor a local job.

```ruby
uri = "s3://my-archive/archives/photos.gga"
plan = client.plan_restore(uri, tier: :bulk, days: 3)
version = plan.before.object.version_id
puts plan.action, plan.restore_bytes
```

`plan_restore` only reads the object's status. `client.restore(uri, version_id:
version, tier: :bulk, days: 3)` submits the request and can incur AWS charges.
Poll `client.restore_status(uri, version_id: version)` until `available` is
true, then read through the Application API.

```ruby
source = client.open(uri, version_id: version)
app.extract(source, "restored-from-s3", selection)
```

Creating buckets and searching across archives are not available in Ruby.

## Errors

Every failure of the library derives from `Gagarchive::Error`. Exceptions
raised by your IO objects and blocks pass through unchanged. Invalid arguments
raise `ArgumentError`, `TypeError` or `RangeError`. A closed handle raises
`IOError`, and one that is already in use raises `ThreadError`.

| Exception | Meaning |
| --- | --- |
| `NotFoundError` | The path is not in the archive. |
| `UnavailableError` | A read or write failed or was too short. For local files `cause` is the `Errno` exception. |
| `MalformedError`, `IntegrityError` | Invalid bytes, or a digest that does not match. |
| `UnsupportedError`, `ResourceLimitError` | Not supported, or over a limit or the free disk space. |
| `AlreadyExistsError`, `SourceChangedError` | A destination exists, or an input changed while in use. |
| `CancelledError` | Stopped by a token, a pause or `Writer#close`. Jobs stay resumable. |
| `ExpiredSessionError`, `CredentialsError` | Renew or configure credentials and create a new client. |
| `AccessDeniedError`, `MissingRegionError` | Fix the permissions or the region. |
| `RestoreRequiredError` | Restore the archive before reading it. |

`kind` is a stable name for the category. When a job refuses an operation,
`reason` is a value such as `:busy` or `:cancelled`. Messages leave out paths,
URLs and AWS diagnostics, so they are safe to log.
