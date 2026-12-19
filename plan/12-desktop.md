# 12. Build the desktop archive manager

**Scheduled after** the [first CLI and Rust release](15-release.md).
**Depends on** [08](08-resumability.md), [09](09-restore.md) and
[11](11-onboarding.md).
**Outcome.** A personal user can archive a folder, close the app, and
return later to browse or recover a file without using the terminal.

## Work

- [ ] Connect Tauri commands to the public Application API in-process. Keep
  credentials in the native provider. Expose only the data and actions
  needed by the UI. Share AWS profiles and job storage with the CLI.
- [ ] Accept explicit local paths and S3 URIs. If the UI needs saved
  locations, store names, paths or prefixes, regions and profile references
  separately from [cross-archive search](10-catalog.md). Resolve each
  location before starting a job and pin its destination.
- [ ] Subscribe to typed job events. Map user actions to the same pause,
  resume, cancel, setup, and restore methods used by headless callers.
  Keep retries, safe extraction, and SQLite access in the libraries.
- [ ] Support opening an archive or a detached index, dragging in a source
  folder, choosing local or S3 output, and reviewing storage estimates.
  Present a matched archive and index together with a visible pairing state.
- [ ] Show file counts, bytes processed, bytes confirmed, and retry state
  separately. Offer pause, resume, and explicit cancellation. Explain when
  source changes or expired credentials require attention.
- [ ] Browse and filter an open index offline. Preview available content
  and extract selected files. For cold files, show the whole archive size,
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
