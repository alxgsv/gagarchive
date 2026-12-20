<h1 align="center">
  <img src="docs/iceberg.svg" alt="" width="656"><br>
  Gagarchive
</h1>

Put files in S3 Glacier Deep Archive and still see what you have there.

Gagarchive is an archive format that keeps a copy of its index outside the
archive. The archive goes to cold storage. The small index stays online, so
you can search file names at any time and restore only the archive you need.
This repository has the format specification, the `gaga` command, a desktop
app and libraries for Rust, Python, Ruby and JavaScript.

## Why

Deep Archive costs about [$1 per TB a month](https://aws.amazon.com/about-aws/whats-new/2019/03/S3-glacier-deep-archive/)
in the cheapest regions. The price comes with conditions:

- **Small files are expensive.** AWS bills [40 KB of metadata](https://docs.aws.amazon.com/AmazonS3/latest/userguide/glacier-storage-classes.html)
  for every object. With 10 KB files, that is four times the data itself.
- **Reading is slow and paid.** You pay per request and per GB restored, then
  [wait 9 to 48 hours](https://docs.aws.amazon.com/AmazonS3/latest/userguide/restoring-objects-retrieval-options.html).

The usual answer is to bundle files into large archives. But then you cannot
tell which archive holds the photo you want until you restore them and look.
Gagarchive splits the two:

| File | Where it lives | What it holds |
| --- | --- | --- |
| `photos.gga` | Deep Archive | The files and an embedded index |
| `photos.ggi` | S3 Standard or your disk | A copy of the index with paths, sizes and file locations |

![The archive holds a header, the files and an index with the path, size, offset and hash of each file. The external index is a byte-for-byte copy of that index.](docs/format.svg)

Once an archive is restored, you can read one file from it over S3 or HTTP
without downloading the rest. Each file is stored as-is or compressed on its
own with Zstandard. If you lose the `.ggi`, the `.gga` is still
complete on its own. See the [comparison](docs/comparison.md) with ZIP, TAR
indexes, Kopia and other tools.

## Quick start

### Mac app

To work in a window instead of the terminal,
[download Gagarchive for Mac](https://github.com/alxgsv/gagarchive/releases/download/v0.1.0/gaga-desktop-0.1.0-aarch64-apple-darwin.dmg).
Open the disk image and drag Gagarchive to Applications. The app is signed and
notarized. It needs Apple Silicon and macOS 12 or newer, but not the `gaga`
command. See the [desktop guide](desktop/README.md) for what it can do.

### Command line

Install `gaga` on a Mac with Apple Silicon or on x86-64 Linux with glibc 2.34
or newer:

```sh
curl -fsSL https://raw.githubusercontent.com/alxgsv/gagarchive/main/install.sh | sh
```

The [script](install.sh) checks the download and installs into `~/.local/bin`.
On other systems, build `gaga` with Rust 1.94.1+ and a C toolchain:

```sh
cargo install --locked --git https://github.com/alxgsv/gagarchive gaga-cli
```

See the [release guide](docs/release.md) for installer options, manual
installation, compatibility and recovery tests.

Try it on a local directory. No AWS account is needed.

```sh
gaga pack ./photos -o photos.gga --index      # Writes photos.gga and photos.ggi
gaga ls photos.ggi '**/*birthday*.jpg'        # Needs only the index
gaga extract photos.gga 2024/birthday.jpg -o ./restored
```

### With Deep Archive

The [AWS setup guide](docs/aws-setup.md) creates a private bucket and checks a
small test backup. After that, one command streams a directory to S3. The
archive goes to Deep Archive and the index to S3 Standard.

```sh
gaga pack ./photos -o s3://my-archive/archives/photos.2024.gga --dry-run
gaga pack ./photos -o s3://my-archive/archives/photos.2024.gga --progress
```

Years later, find the file by a part of its name. This reads only the index.

```sh
gaga ls s3://my-archive/archives/photos.2024.ggi '**/*birthday*.jpg'
```

Request a temporary copy of that one archive. **AWS charges for this.** Once
`available` is true, extract the file.

```sh
gaga restore s3://my-archive/archives/photos.2024.gga --tier bulk --days 7
gaga status s3://my-archive/archives/photos.2024.gga --json
gaga extract s3://my-archive/archives/photos.2024.gga 2024/birthday.jpg -o ./restored
```

## Status

Gagarchive is new. Keep your originals.

- The format specification is a draft.
- Writing to S3, resumable jobs and the language bindings are experimental.
- `gaga ls` searches one index at a time. Search across all archives is
  [planned](plan/10-catalog.md).

## Documentation

| Guide | What is inside |
| --- | --- |
| [AWS setup](docs/aws-setup.md) | Account, private bucket, sign-in and a first backup |
| [Command line](docs/cli.md) | Globs, packing, resumable jobs, reading over HTTP, JSON output, exit codes |
| [Amazon S3](docs/s3.md) | Credentials, uploads, restores, resuming and recovery |
| [Desktop app](desktop/README.md) | Native macOS preview: browse, create, upload and restore |
| [Rust](docs/rust.md) | `gaga-core` for the format, `gaga-app` for directories, HTTP and S3 |
| [Python](python/README.md), [Ruby](ruby/README.md), [JavaScript](typescript/README.md) | Bindings to the Rust libraries. JavaScript covers Node.js and browsers. |
| [Format specification](docs/format-v1.md) | The bytes of version 1, with [test vectors](tests/vectors/) for other implementations |
| [Contributing](CONTRIBUTING.md) | Building and testing this repository |

## License

[BSD Zero Clause](LICENSE) (0BSD). Use it for anything, no attribution required.
Third-party dependencies keep their own licenses.
