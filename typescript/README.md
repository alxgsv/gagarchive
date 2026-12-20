# Gagarchive for JavaScript and TypeScript

**Experimental.** Read and write [Gagarchive](../README.md) files from Node.js,
and read single files out of remote archives in a browser. All packages run the
Rust libraries. They neither need nor start the `gaga` command.

| Import | Purpose |
| --- | --- |
| `gagarchive` | Format API for Node.js. Read and write archives through paths, bytes and streams. |
| `gagarchive/app` | Application API for Node.js. Pack, list, verify and extract directories. Run local jobs. |
| `gagarchive/s3` | Amazon S3 reads, uploads, jobs and restores. Also needs the package `gagarchive-s3`. |
| `gagarchive-browser` | The reader of the Format API as WebAssembly. No native code and no access to files. |

Node.js 22.18+ on macOS and Linux is supported. The packages are ES modules
with strict type definitions, which list every function and option. Local use
reads no AWS settings.

## Install from source

The packages are not on npm yet. Building needs Rust 1.94.1+, a C toolchain and
Clang with WebAssembly support for the browser package. Run these commands in
`typescript/`.

```sh
npm ci
node scripts/build.ts
npm pack ./packages/gagarchive ./packages/gagarchive-s3 ./packages/gagarchive-browser
```

Then install the `.tgz` files that your project needs. The native modules are
built for the current system only.

S3 support is a separate package because the AWS SDK makes up more than half
of its size. `gagarchive-s3` must have exactly the version of `gagarchive`.
Without it, or with another version, importing `gagarchive/s3` throws an error
that says what to install, and everything else keeps working.

## Write an archive

Add entries in order. Sort complete paths with `comparePaths`, because the
default order of JavaScript strings differs for some characters. Add each
directory before its contents.

```ts
import { createWriter, openArchive } from "gagarchive";
import { createReadStream } from "node:fs";

const writer = await createWriter("notes.gga", { index: "notes.ggi" });
await writer.addDirectory("notes");
await writer.addFile("notes/a.txt", new TextEncoder().encode("abc"), {
  codec: "store",
  mtimeNs: 1_700_000_000_123_456_789n,
});
await writer.addFile("notes/cover.jpg", createReadStream("photos/cover.jpg"));
const info = await writer.finish();
console.log(info.archiveId, info.archiveSize);
```

- An input is bytes, a `Blob` or any iterable of `Uint8Array`, such as a
  stream. It is read only as fast as the archive is written.
- An output is a path, a Node.js or web stream, or a function. The writer waits
  for it and never closes it.
- A path is written to a private file in the same directory and appears only
  when complete. Existing files are never replaced. With an index, the
  archive appears first. Bytes already sent to a stream stay there.
- Wait for each call before making the next one. Any failure ends the writer.
- `close()` discards an unfinished archive. `await using` calls it for you.

## Read an archive

```ts
const reader = await openArchive("notes.gga", { index: "notes.ggi" });
const entry = await reader.lookup("notes/a.txt");
console.log(entry.originalSize, entry.mode, entry.mtimeNs);
const data = await reader.read("notes/a.txt");
for await (const { path, kind } of reader.entries("notes")) {
  console.log(path, kind);
}

let size = 0;
for await (const part of await reader.stream("notes/cover.jpg")) {
  size += part.length;
}
```

Sizes, offsets and times are `bigint`, because a number is exact only up to
2<sup>53</sup>. `mode` and `mtimeNs` are `null` when the archive does not
record them. Paths keep their exact spelling. Use `openIndex` to browse a
detached `.ggi` and `verify()` to check a complete archive.

An archive can also be bytes, a `Blob`, or an object with a `size` and a
method `read(offset, length)`. Do not change it while a reader uses it.

### When the contents are known to be right

A digest is known to match only at the end of a file. `read()` returns nothing
on a mismatch. A stream delivers earlier parts first, withholds the last one,
and then fails instead of ending. Treat streamed data as provisional until the
stream has ended.

To limit memory on untrusted archives, pass `maxOutputBytes`, `maxRootBytes`
and `maxDirectoryBytes`. One stored block of 64 KiB can expand to gigabytes.

### Cancellation

Every operation that can take long accepts an `AbortSignal` and rejects with a
`CancelledError`, whose `cause` is the reason of the signal. A writer has one
signal for its whole life, which `createWriter` takes. An operation that can no
longer be stopped, such as a single request to S3 that is already on its way,
ends normally instead. Short calls on jobs, such as `status()`, `pause()` and
`cancel()`, take no signal.

```ts
const signal = AbortSignal.timeout(60_000);
await reader.verify({ signal });
```

Leaving a `for await` loop early or cancelling a stream stops the work behind
it and does not affect your signal. Work stops between blocks of at most
64 KiB.

In a browser, decoding shares the thread with the page and gives way to other
work about every 10 ms.

## Read a remote archive in a browser

`fetchSource` requests only the ranges that it needs: the end of the object,
its header, and then one index page or the contents of one file.

```ts
import { fetchSource, openArchive } from "gagarchive-browser";

const url = "https://archives.example.com/photos.gga";
const remote = await openArchive(await fetchSource(url));
for await (const entry of remote.entries("2024")) {
  console.log(entry.path, entry.originalSize);
}
const image = await remote.read("cover.jpg");
document.querySelector("img")!.src = URL.createObjectURL(
  new Blob([image as Uint8Array<ArrayBuffer>]),
);
```

`fetchSource` works the same in Node.js. An archive that the user has chosen
needs no server at all.

```ts
const input = document.querySelector<HTMLInputElement>("input[type=file]")!;
const local = await openArchive(input.files![0]!);
console.log(local.info.entryCount);
```

The module finds its `.wasm` file next to itself, which most bundlers
understand. For others, serve `gagarchive-browser/gaga_wasm_bg.wasm` yourself
and pass its URL to `initialize` first. A Content Security Policy needs
`'wasm-unsafe-eval'` in `script-src`.

### CORS

The server must support range requests and send a strong `ETag`. From another
origin it must also allow two request headers and expose two response headers.
This is a complete CORS configuration for an S3 bucket.

```json
[
  {
    "AllowedOrigins": ["https://app.example.com"],
    "AllowedMethods": ["GET"],
    "AllowedHeaders": ["Range", "If-Match"],
    "ExposeHeaders": ["Content-Range", "ETag"],
    "MaxAgeSeconds": 3600
  }
]
```

Add `Authorization` to the allowed headers if you pass it in `headers`. CORS
only decides which pages can read a response. It does not protect the archive.

### Cancel a request

Aborting a signal closes the connection. Without it, an abandoned download
would go on in the background.

```ts
const controller = new AbortController();
const button = document.querySelector("button")!;
button.addEventListener("click", () => controller.abort("no longer needed"));
try {
  await remote.read("2024/video.mp4", { signal: controller.signal });
} catch (error) {
  console.log((error as Error).name, (error as Error).cause);
}
```

### Immutable URLs

An index is only useful for the exact bytes that it describes. Publish every
archive under a name of its own, such as one with its ID, and never replace
it. `fetchSource` notices a replacement anyway: it pins the `ETag` of its first
response and fails with a `SourceChangedError` when that changes. Open the
archive again to read the new version.

```ts
import { SourceChangedError } from "gagarchive-browser";

const open = async () => openArchive(await fetchSource(url));
let current = await open();
try {
  await current.verify();
} catch (error) {
  if (!(error instanceof SourceChangedError)) throw error;
  current = await open();
}
```

A server that ignores ranges answers with status 200 and the whole object. The
connection is then closed without downloading it, and the error has `status`
200. Responses are never taken from the HTTP cache, and redirects are refused.

### Expired signed URLs

Never put AWS credentials into a page. Let your server sign a URL that is
valid for one object and a short time. Pass a function that returns such a
URL. When the server answers 401 or 403, it is called once more and the
request is repeated. The new URL must lead to the same version.

```ts
const signed = await openArchive(
  await fetchSource(async () => {
    const response = await fetch("/api/archive-url");
    return response.text();
  }),
);
```

With a fixed URL, the operation fails with an `UnavailableError` whose
`status` is 403.

## Work with directories

One call passes the whole request to Rust, which works outside the event loop.
Existing files are not replaced, and extraction cannot leave the destination.

```ts
import { Selection, extract, listEntries, pack, verify } from "gagarchive/app";

const report = await pack("photos", "photos.gga", { index: true });
console.log(report.entries, "entries");
const selection = new Selection(["2024/**/*.jpg", "cover.jpg"]);
for await (const { path } of listEntries("photos.ggi", selection)) {
  console.log(path);
}
await extract("photos.gga", "restored", { selection });
await verify("photos.gga", {
  onProgress: ({ completedEntries, inputBytes }) => {
    console.log(completedEntries, inputBytes);
  },
});
```

A `Selection` works the same for listing and extraction and follows the
[CLI pattern rules](../docs/cli.md#selecting-entries). Use
`Selection.literal(paths)` for names that contain glob characters.
`Source.http(url)` reads an archive over HTTP(S) in native code.

`onProgress` is called at most every 50 ms and once at the end. It gets the
latest totals and can skip intermediate values. An exception in it cancels the
operation and is thrown after the operation has stopped.

### Resume local packing

```ts
import { PackJobs } from "gagarchive/app";

const jobs = await PackJobs.open("jobs");
const job = await jobs.create("photos", "large.gga");
console.log(job.id);
await job.resume();
```

After an interruption, even in another process, continue with
`(await jobs.get(id)).resume()`. Keep the jobs directory outside the input.
`pause()` asks a running worker to stop, `cancel()` discards an idle job, and
`status()` shows its [phase](../docs/cli.md#resumable-job-states). Aborting the
signal of `resume()` or dropping a handle leaves the job resumable. The CLI can
use the same directory through `--jobs-dir`.

## Amazon S3

Each `S3Client` resolves its own profile, region and credentials through the
standard AWS chain and keeps its own cache. See the
[AWS setup guide](../docs/aws-setup.md) for the bucket and permissions.

```ts
import { ExpiredSessionError, S3Client, UploadJobs } from "gagarchive/s3";

const client = await S3Client.create({ profile: "backup", region: "eu-west-1" });
const uploads = await UploadJobs.open("upload-jobs");
const target = "s3://my-archive/archives/photos.gga";
const upload = await uploads.createPack(client, "photos", target);
console.log(upload.id);
try {
  await upload.resume(client);
} catch (error) {
  if (!(error instanceof ExpiredSessionError)) throw error;
  console.log("Run aws sso login, create a new S3Client and resume again");
}
```

Continue the job in any process with `(await uploads.get(id)).resume(client)`.
The journal stores the profile and region but no credentials. Confirmed parts
are not sent again. `createUpload` sends an existing archive, and
`client.pack` prepares a one-shot transfer with a plan to review first.

Archives use Deep Archive by default, where reads need a
[restore](../docs/s3.md#find-and-restore-a-file). Restores belong to an archive
and its version. They depend on neither a selection nor a local job.

```ts
const plan = await client.planRestore(target, { tier: "bulk", days: 3 });
const versionId = plan.before.object.versionId ?? undefined;
console.log(plan.action, plan.restoreBytes);
```

`planRestore` only reads the status of the object. `client.restore` takes the
same options, submits the request and can incur AWS charges. Poll
`client.restoreStatus(uri, { versionId })` until `available` is true, then read
through the Application API.

```ts
const source = await client.open(target, { versionId });
await extract(source, "restored-from-s3", { selection });
```

Creating buckets and searching across archives are not available yet.

## Errors

Every failure of the library is a `GagaError`. Exceptions thrown by your
sources, streams and callbacks pass through unchanged. Invalid arguments throw
a `TypeError` or `RangeError`.

| Error | Meaning |
| --- | --- |
| `NotFoundError` | The path is not in the archive. |
| `UnavailableError` | A read or write failed or was too short. `code` is set for local files and `status` for HTTP. |
| `MalformedError`, `IntegrityError` | Invalid bytes, or a digest that does not match. |
| `UnsupportedError`, `ResourceLimitError` | Not supported, or over a limit or the free disk space. |
| `AlreadyExistsError`, `SourceChangedError` | A destination exists, or an input changed while in use. |
| `CancelledError` | Stopped by a signal or a pause. Jobs stay resumable. |
| `ExpiredSessionError`, `CredentialsError` | Renew or configure AWS credentials and create a new client. |
| `AccessDeniedError`, `MissingRegionError` | Fix the AWS permissions or the region. |
| `RestoreRequiredError` | Restore the archive before reading it. |

`kind` is a stable name for the category. When a job refuses an operation,
`reason` is a value such as `"busy"` or `"cancelled"`. Messages leave out
paths, URLs and AWS diagnostics, so they are safe to log.
