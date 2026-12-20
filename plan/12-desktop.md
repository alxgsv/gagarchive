# 12. Build the desktop archive manager

**Started before** the [first CLI and Rust release](15-release.md).
Desktop packaging remains outside that release.
**Depends on** [08](08-resumability.md), [09](09-restore.md) and
[11](11-onboarding.md).
**Outcome.** A personal user can archive a folder, close the app, and
return later to browse or recover a file without using the terminal.

## Local browser preview

- [x] Build the [native Rust view](../desktop/src/view.rs) with GPUI and
  GPUI Kit in an independent workspace. Keep the CLI and library builds
  free of desktop dependencies.
- [x] Open a local archive or detached index through a native file picker
  or drop. Run [archive operations](../desktop/src/browser.rs) in-process
  on background tasks using the public Application API.
- [x] Display embedded, matched and detached index states. Filter by path
  offline, page through results and select entries using the keyboard.
- [x] Extract a file or directory with a literal selection into a chosen
  folder. Recheck the listed root digest and pairing before writing.
  Support cancellation and preserve existing files.
- [x] Bind cancellation to the active operation. Filter the in-memory
  listing synchronously and keep focus in the input during IME composition.
  Exercise the window with [GPUI regression tests](../desktop/src/tests.rs).
- [x] Select multiple entries on the current page with Space,
  Shift+arrows or pointer modifiers, select the page with the platform
  select-all shortcut, show selection totals in the inspector, and extract
  the literal paths together.
- [x] Create a local archive from a folder or file through **New Archive…**
  or by dropping a folder. Choose compression, an optional external index
  and resumable packing, choose the destination in a native picker, show
  live entry and byte progress while packing on a background task, support
  cancellation, and open the finished archive in the browser. Resumable
  creation uses `PackJobs`, so pausing leaves a job that can be resumed
  from the Jobs panel.
- [x] List local `PackJobs` from the shared CLI job store in a Jobs panel.
  Show phase, running state and durable progress; pause, resume and cancel
  jobs; refresh while workers run.
- [x] Enable the `gaga-app` `s3` feature in the desktop workspace only.
  Open explicit `s3://bucket/key.gga` and `s3://bucket/key.ggi` locations
  through the **Open S3…** panel, file menu and shortcut. Pass optional AWS
  profile and region references through native `AwsOptions` and the SDK
  environment; keep credentials in the native provider and out of the UI
  and plaintext settings. Browse and filter pinned S3 archives and detached
  indexes. Detached S3 indexes remain browsing-only, and extraction uses
  checked Application API pairing that rechecks identity before writing.
  Opening S3 locations never requests restoration.
- [x] Guide [AWS setup](../desktop/src/setup.rs) with the same inspection,
  plan and application calls as `gaga init`. Check an existing prefix or
  show an explicit creation plan, require exact bucket name confirmation
  and recheck the identity before writing. Offer to save or browse the result.
- [x] [Browse S3 folders](../desktop/src/s3_browser.rs) one page at a time
  using a bucket or prefix. Show archive and index sizes and storage classes,
  open a listed object and review a restore without requesting retrieval.
- [x] Store [named locations](../desktop/src/locations.rs), prefixes, region
  and profile references and optional object versions separately from
  [cross-archive search](10-catalog.md). Resolve locations in the open,
  restore and transfer forms and pin the reviewed destination in the job.
- [x] List S3 `UploadJobs` from the shared job store alongside local
  `PackJobs` in the Jobs panel. Show kind (`upload` or `s3-pack`), phase,
  running, idle or paused state, confirmed bytes and exact or estimated
  archive size. Pause, resume and cancel through `UploadJobs`; build each
  native `S3Client` from the job's saved AWS profile and region hints, and
  report ownership conflicts, missing uploads and changed sources without
  exposing credentials.
- [x] Choose an S3 archive output in the creation panel, with optional AWS
  profile and region references and an explicit archive storage class
  (Deep Archive by default or Standard; the sibling `.ggi` index stays in
  Standard). Before starting, run the native planning call to review both
  destinations, storage classes, upper-bound encoded sizes, part size,
  local scratch estimate and staging prefix without sending S3 requests. Start
  one-shot transfers or resumable `UploadJobs` jobs, preserve pause, resume
  and cancel in the shared Jobs panel, and open Standard archives or
  detached `.ggi` indexes when creation finishes.
- [x] Upload existing local archives from the file picker or open listing
  through the S3 estimate panel. Resolve bucket and prefix destinations,
  check the reviewed source before transfer, and publish the embedded
  index alongside the original archive in one-shot or resumable mode.
- [x] Connect [S3 restore](../desktop/src/restore.rs) to the Application API
  with native AWS profiles. Review the whole archive size, selected bytes,
  retrieval tier, duration and expiration. Require explicit submission and
  check S3 by URI and version on relaunch. Keep restore separate from Jobs.
  Preserve multiple selections from a local or S3 index and verify archive
  identity and root digest before offering literal extraction.

See the [walkthrough](../desktop/README.md#desktop-preview) and
[checks](../CONTRIBUTING.md#desktop-preview). The current preview keeps
the bounded listing in native memory. Extend it to larger archives without
requiring a persistent catalog. The [optional catalog](10-catalog.md) remains
deferred until after the first release.

## Remaining work

- [ ] Subscribe to typed S3 job events instead of polling. Keep retries,
  safe extraction and SQLite access in the libraries.
- [ ] Show persisted retry/error state for S3 jobs when the library exposes
  it, separate from transient action errors.
- [ ] Preview available file contents and support the shared glob selection
  for patterns. Keep clicked paths literal.
- [ ] Open `.gga` and `.ggi` files by double-clicking them in Finder or
  through **Open With**. Declare both types in the app bundle's Info.plist
  and handle the system's open requests at launch and while running, through
  the same checks as the file picker. Keep an active operation running and
  its state intact when another file arrives.

## Acceptance

Run the desktop app without the `gaga` binary or a catalog. Start a job in
the CLI, pause it, and resume it in the app. Verify simultaneous
writers cannot take the same job. Quit during a simulated restore, relaunch,
and recover a selected file. Test offline browsing of Unicode names and
keyboard-only operation. Previewing a cold file never requests restoration.
Double-click a `.gga` and a `.ggi` in Finder with the packaged app closed,
then again with it open, including a Unicode name.
