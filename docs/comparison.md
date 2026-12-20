# Comparison with other approaches

## Why group small files?

Object stores charge for requests as well as storage. Consider the example
from the [original README](https://github.com/alxgsv/gagarchive/blob/66fbcb0ccadc072fae806f2123fe7f48386eccb1/README.md),
first committed on December 13, 2017. At an illustrative price of $0.005 per
1,000 PUT requests, storing 1 TB of data costs the following in initial
upload requests.

| Layout | PUT requests | Request cost |
| --- | ---: | ---: |
| Individual 10 KB files | 100,000,000 | $500.00 |
| 100 MB archives with embedded indexes | 10,000 | $0.05 |
| The same archives plus one external index per archive | 20,000 | $0.10 |

This estimate uses decimal units and one PUT per object. It ignores
compression, index overhead, multipart uploads, storage, and retrieval fees.

Deep Archive also bills [40 KB of metadata](https://docs.aws.amazon.com/AmazonS3/latest/userguide/glacier-storage-classes.html)
for each object, 8 KB of it at the S3 Standard rate. For the individual
10 KB files above, that adds 4 TB of billed metadata to 1 TB of data.

## Related projects

If you need one photo from years of archives, use the `.ggi` files to find
the `.gga` that contains it. The CLI previews, requests, and checks the
restore for that object. S3 makes a temporary copy of the **whole `.gga`
object** available. The client then fetches the index metadata it needs
and the selected file's byte range. Each `.gga` embeds its own index, so
you can also read the restored archive on its own if you lose the `.ggi`.
[Find and restore a file](s3.md#find-and-restore-a-file) ·
[AWS restore documentation](https://docs.aws.amazon.com/AmazonS3/latest/userguide/restoring-objects.html)

- **COTAR** stores path hashes and byte locations in `.tar.index`. A
  readable index can locate a file by its exact path before S3 restores
  the TAR. To discover a path from a partial name or a glob while the TAR
  is offline, you would need to keep a separate listing of the original
  paths. Gagarchive's `.ggi` already contains those paths and can be
  scanned directly.
  [COTAR core documentation](https://github.com/linz/cotar/tree/master/packages/core#readme)
- **CloudZip** reads the central directory from the ZIP object. Its normal
  listing and extraction commands both have to wait until that object is
  readable. [CloudZip README](https://github.com/ozkatz/cloudzip#readme)
- **ARCX** also keeps its manifest inside the archive, so remote listing
  has to wait for restoration. Extraction then reads the manifest and
  decompresses the blocks that contain the requested file, which may
  also contain other files. [ARCX README](https://github.com/HighpassStudio/arcx#readme)
- **MinIO zipindex** preserves file names in a compact ZIP index that can
  be generated and saved before the ZIP moves to Deep Archive. The Go
  library leaves index discovery, searching across archives, and the S3
  restore workflow to the application.
  [zipindex README](https://github.com/minio/zipindex#readme)
- **AWS Small Files Archiver** can browse cold TARs through a shared
  S3 Tables manifest. Its range-based extraction works on restored,
  uncompressed TARs. Gagarchive needs only the per-archive `.ggi` for
  offline browsing and supports range extraction with per-file compression.
  [Small Files Archiver README](https://github.com/aws-samples/small-files-archiving-solution#readme)
- **Kopia** keeps deduplicated snapshots in a shared backup repository.
  Its documentation says the repository requires storage with immediate
  reads and excludes delayed-access classes such as Deep Archive.
  [Kopia storage classes](https://kopia.io/docs/advanced/storage-tiers/)

ZIP64 with a separate index is a viable way to retain ZIP compatibility.
The ZIP64 format keeps the central directory inside the archive, so that
workflow needs an additional index format and tools that can publish and
browse the index independently. Gagarchive specifies both representations
of the same paged index and ships the tools to use them together.
[ZIP format specification](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT)
