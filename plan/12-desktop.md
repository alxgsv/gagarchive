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

See the [walkthrough](../README.md#desktop-preview) and
[checks](../CONTRIBUTING.md#desktop-preview). The current preview keeps
the bounded listing in native memory. Extend it to larger archives without
requiring a persistent catalog. The [optional catalog](10-catalog.md) remains
deferred until after the first release.

## Remaining work

- [ ] Connect S3 commands to the Application API. Keep credentials in the
  native provider. Share AWS profiles and job storage with the CLI.
- [ ] Accept explicit S3 URIs. If the UI needs saved
  locations, store names, paths or prefixes, regions and profile references
  separately from [cross-archive search](10-catalog.md). Resolve each
  location before starting a job and pin its destination.
- [ ] Subscribe to typed S3 job events. Map S3 user actions to the same
  pause, resume, cancel, setup, and restore methods used by headless callers.
  Keep retries, safe extraction, and SQLite access in the libraries.
- [ ] Support choosing S3 output and reviewing full storage estimates before
  creation. Local creation already warns about temporary staging space.
- [ ] Show confirmed bytes and retry state for S3 jobs separately. Explain
  when source changes or expired credentials require attention.
- [ ] Preview available content and support multiple selections for
  cold files. For cold files, show the whole archive size,
  selected file size, tier and expiration. Require an explicit restore action.
  Query S3 status by archive URI and version on relaunch. Use literal
  paths for clicked entries and the shared glob selection for patterns.
  Keep restore separate from local pause, resume and cancel controls.

## Acceptance

Run the desktop app without the `gaga` binary or a catalog. Start a job in
the CLI, pause it, and resume it in the app. Verify simultaneous
writers cannot take the same job. Quit during a simulated restore, relaunch,
and recover a selected file. Test offline browsing of Unicode names and
keyboard-only operation. Previewing a cold file never requests restoration.
