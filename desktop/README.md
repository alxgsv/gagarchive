# Desktop preview

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../docs/desktop-dark.png">
  <img src="../docs/desktop-light.png" alt="The desktop app with photos.2024.gga open. Four files are checked in the list, and the inspector shows their total size and an Extract Selected button." width="1112">
</picture>

The [desktop app](../desktop) is a native Rust client built with
[GPUI](https://github.com/zed-industries/gpui) and
[GPUI Kit](https://github.com/longbridge/gpui-kit). It calls the Application
API directly.

## Install

For a Mac with Apple Silicon, download the signed and notarized
[disk image](https://github.com/alxgsv/gagarchive/releases/download/v0.1.0/gaga-desktop-0.1.0-aarch64-apple-darwin.dmg)
from the [0.1.0 release](https://github.com/alxgsv/gagarchive/releases/tag/v0.1.0).
Open it and drag Gagarchive to Applications. Open archives from inside
the app, because double-clicking them in Finder is not supported yet.

To build from source instead, use macOS with Xcode and Rust 1.100 or newer.
Run the app from the repository root.

```sh
cargo run --locked --manifest-path desktop/Cargo.toml
```

## Limits

This preview keeps one listing in memory, up to 100,000 entries and
16 MiB of UTF-8 path names. Use the [CLI](../docs/cli.md) for larger listings,
globs and direct S3 packing options outside the app.

## Browse and extract

Drop a local file into the window or press **⌘O**. Try
[unicode.ggi](../tests/vectors/unicode.ggi) to browse an index offline.
Open [unicode.gga](../tests/vectors/unicode.gga) to check the sibling and
extract files. The window distinguishes an embedded index, a matched
pair and a standalone index. Matching checks the archive identity and
footer. File contents are verified during extraction.

The sidebar holds the main actions. In a narrow window it folds to icons
with tooltips.

Local browsing needs no catalog, CLI installation or AWS credentials.
Extraction preserves relative paths and refuses to overwrite existing
files. After cancellation or failure, previously extracted files remain.

### Keyboard and mouse

| Input | Action |
| --- | --- |
| **⌘O** / **⇧⌘O** | Open a local file / an S3 location |
| **⌘N** / **⌘U** | Create an archive / upload an existing one to S3 |
| **⌘J** | Show jobs |
| **⌘F**, then **↓** or **Enter** | Filter by a substring of the full path, then focus the results |
| Arrow keys, **Page Up** / **Page Down** | Select a file or directory, change pages |
| **Space**, **Shift+↑/↓** | Check an entry, extend a range |
| Click a checkbox | Check or uncheck one entry |
| **Shift-click** a row or checkbox | Extend a range |
| **⌘-click** / **Ctrl-click** | Toggle one row |
| **⌘A** / **Ctrl+A** | Select the current page |
| **⌘I** | Show or hide the inspector, which totals multiple selected entries |
| **Enter** in the list, **⇧⌘E** | Choose a destination and extract, even with the inspector hidden |
| **Esc** | Clear a selection in the list, or cancel an operation |

The filter is literal, so `[a]*` matches just those characters.

## Create an archive

Use **⌘N** or **New Archive…** to archive a folder or file. Choose the
source, review compression (**Auto**, **Store** or **Zstandard**), the
optional external `.ggi` index and **Resumable**, then choose a destination;
the app adds the `.gga` extension when it is missing, shows live entry and
byte progress, and opens the result when it finishes. Resumable creation
writes checkpoints to the shared job store, so pausing keeps the job in
**Jobs**. Dropping a folder also starts this flow.

To write straight to S3, switch **Destination** in the creation panel to
**S3 archive**. Enter an explicit `s3://bucket/key.gga` destination, optional
AWS profile and region, and an archive storage class (**Deep Archive** by
default or **Standard**). The sibling `.ggi` index is always published in Standard storage.

Choose **Review Estimate** to inspect both destinations, storage classes,
upper-bound archive and index sizes, part size, local scratch space and
staging prefix before starting; no S3 requests are sent while estimating.
**Start S3 Creation** streams the archive directly to S3, or creates a
resumable `UploadJobs` job in the shared **Jobs** panel when **Resumable**
is on. Standard archives open in the browser. Deep Archive creations open
their `.ggi` index for browsing and selection. Credentials stay in the native AWS
provider.

## Upload an existing archive

To upload an existing local archive, choose **Upload Archive…** in the
sidebar, press **⌘U**, or use **File > Upload Archive to S3…** to open the
file picker. For the archive that is already open, choose **Upload to S3…**
below the list. The entire `.gga` is uploaded unchanged, even when the
listing is filtered. The app publishes the embedded index as a separate
Standard `.ggi` and ignores any local sidecar.

Enter a full destination such as `s3://bucket/backup/photos.gga`, or keep
the filename by entering `s3://bucket` or `s3://bucket/backup/`. Choose
**Review Estimate** to confirm both resolved keys and file sizes without
sending S3 requests, then **Start Upload**. The same AWS settings, storage
classes and **Resumable** option apply. Existing objects are never
overwritten. After upload, the app opens the Standard archive or the index
for Deep Archive.

## Set up AWS

Choose **Set Up AWS…** in the sidebar, the **File** menu or **Open S3…**.
Use an [existing AWS sign-in or workload role](../docs/aws-setup.md). The wizard
uses the native SDK and never asks for keys. It does not edit AWS profiles,
IAM policies or lifecycle rules.

1. Enter a bucket in your own account, such as `s3://my-archive`, or a
   folder ending in `/`, such as `s3://my-archive/photos/`. You can also
   choose **Saved Locations…**. Specify a profile and region or leave them
   blank to use the AWS defaults.
2. For **Existing bucket**, choose **Check Access**. This read-only check
   shows your AWS account, caller ARN, region, prefix, required permissions
   and default storage classes. It checks listing access. Upload, restore,
   bucket privacy and lifecycle rules need separate checks.
3. To create a bucket, select **New bucket → Review Plan**. Review the
   caller and destination, type the exact bucket name, then click **Create
   Bucket**. The app rechecks the identity and destination before sending
   one creation request. In `us-east-1`, [create the bucket manually](../docs/aws-setup.md#2-choose-a-private-bucket)
   and use **Existing bucket**. If the response is lost, check the existing
   bucket before trying again.
4. Choose **Save Location…** to keep a local shortcut with the resolved
   region, or **Browse** to list the folder. If you created the bucket
   with a provisioning profile, check it again with your daily profile
   before saving or uploading.

## Browse S3 and save locations

Choose **Open S3…** (⇧⌘O), enter a bucket such as `s3://my-archive` or a
prefix such as `s3://my-archive/photos/`, and choose **Browse**. Include the
trailing slash on a folder. Set the AWS profile and region if needed. The
browser lists one level at a time and requires `s3:ListBucket` for the prefix.
You can still open an explicit object URI without listing its parent.

Each S3 page contains up to 100 results before filtering. Only folders,
`.gga` archives and `.ggi` indexes appear. If a page is empty, **Next**
may still be available. Use **Up** or Backspace for the parent, **Page Up**
and **Page Down** for pages, and the arrow keys and **Enter** to open a row.
**Esc** returns to the address form or cancels an active request.

Open a `.ggi` to inspect the index without reading its archive. **Restore…**
on a `.gga` checks availability and lets you review a request. Listing a
folder never requests a restore. After opening a file, **S3 Folder** takes
you back to the previous page. Choose **Refresh** to list that page again.

Choose **Save…** on the address form, in a folder or beside an object. Give
the location a name. Reusing a name for a different address requires
confirmation. **Saved Locations… → Use** fills in the current form without
contacting AWS. **Forget** removes only the saved shortcut after confirmation.

Saved locations live in `~/.config/gaga/locations.json`. They contain a
name, URI, optional profile and region references, and an optional object
version. Credentials stay with the AWS provider. Locations are independent
of restore bookmarks, job records and any archive catalog.

In **New Archive… → S3 archive** or **Upload to S3…**, choose **Saved
Locations…** to reuse a folder or an unversioned `.gga` destination.
A folder supplies a suggested filename for creation and keeps the original
filename for upload. Review the resolved destination before starting.
Editing or forgetting a location leaves existing jobs unchanged.

## Open an S3 location

Use **⇧⌘O**, **Open S3…** or **File > Open S3 Location…** to open an
explicit `s3://bucket/key.gga` archive or `s3://bucket/key.ggi` detached
index. Optionally specify the object's version ID. Leave the AWS profile
and region blank to use
`AWS_PROFILE`, `AWS_REGION`, the shared AWS profile and the SDK provider
chain. Credentials stay in the native AWS SDK provider and are never stored
in the app or its settings. The app pins the selected S3 object version,
filters its paths like a local archive, and uses checked extraction that
rechecks identity and pairing. Opening an S3 location never requests a restore.

## Restore from Deep Archive

To recover files from **Deep Archive**, open a local or S3 `.ggi`, select
files or folders, then choose **Restore…** below the list. For a local
index, enter the matching S3 archive URI. For an S3 index, the app suggests
the sibling `.gga`. Use **Edit Location…** to specify an archive version
or switch to a profile with restore access. Without an index, enter the
`.gga` URI in **Open S3…** and choose **Restore…**.

Review the status, whole archive size and selection size. Choose **Bulk**
or **Standard** and how many days to keep the temporary copy. Only
**Request Restore** sends a restore request. AWS may charge for retrieving
the **whole archive** and storing the temporary copy. The selection controls
what you download once the archive is available.

Use **Refresh Status** to check progress. The app saves a private bookmark
under `~/.local/state/gaga/restores` before submitting a request and checks
S3 on launch. Bookmarks hold the URI, version, object identity, profile and
region references, and index identity and row numbers for a selection.
Requesting the same archive object again replaces its bookmark, including
the saved selection.
After reopening, choose **View Restores…** in the sidebar, then **Check →
Open Archive**. The app checks the embedded index against your original
selection. Extract the selected files normally or choose **Show All Files**.
**Forget** removes the local bookmark. S3 manages the restore and temporary
copy independently of the **Jobs** panel.

## Jobs

Use **⌘J** or **Jobs…** to inspect local resumable packing jobs and S3
`upload` / `s3-pack` jobs from the shared CLI and desktop job store. The
panel lists each job's kind, phase, running/idle/paused state, confirmed
bytes and exact or estimated archive size. Pause running jobs, or resume or
cancel idle jobs. S3 resume and cancel use the native AWS SDK with the
job's saved profile and region hints; credentials stay in the native
provider. Ownership conflicts and missing multipart uploads report
actionable errors.
