# 12. Build the desktop archive manager

**Started before** the [first CLI and Rust release](15-release.md).
Desktop packaging remains outside that release.
**Depends on** [08](08-resumability.md), [09](09-restore.md) and
[11](11-onboarding.md).
**Outcome.** A personal user can archive a folder, close the app, and
return later to browse or recover a file without using the terminal.

## Local browser preview

- [x] Open a local archive or detached index through a native file picker
  or drop. Call the public Application API in-process from
  [Tauri commands](../desktop/src/main.rs) without a CLI or catalog.
- [x] Display embedded, matched and detached index states. Filter by path
  offline, page through results and select entries using the keyboard.
- [x] Extract a file or directory with a literal selection into a chosen
  folder. Recheck the listed root digest and pairing before writing.
  Support cancellation and preserve existing files.
- [x] Match progress dialogs and cancellation to the active operation.
  Ignore stale page replies, preserve focus during IME input, and wait
  for filtered results before moving focus to the list.

See the [walkthrough](../README.md#desktop-preview) and
[checks](../CONTRIBUTING.md#desktop-preview). The current preview keeps
the bounded listing in native memory. Extend it to larger archives without
requiring a persistent catalog.

## Remaining work

- [ ] Connect S3 and job commands to the Application API. Keep credentials
  in the native provider. Share AWS profiles and job storage with the CLI.
- [ ] Accept explicit S3 URIs. If the UI needs saved
  locations, store names, paths or prefixes, regions and profile references
  separately from [cross-archive search](10-catalog.md). Resolve each
  location before starting a job and pin its destination.
- [ ] Subscribe to typed job events. Map user actions to the same pause,
  resume, cancel, setup, and restore methods used by headless callers.
  Keep retries, safe extraction, and SQLite access in the libraries.
- [ ] Support dragging in a source folder, choosing local or S3 output,
  and reviewing storage estimates.
- [ ] Show file counts, bytes processed, bytes confirmed, and retry state
  separately. Offer pause, resume, and explicit cancellation. Explain when
  source changes or expired credentials require attention.
- [ ] Preview available content and support multiple selections.
  For cold files, show the whole archive size,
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
