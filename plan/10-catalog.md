# 10. Search across archives with an optional offline catalog

**Scheduled after** the [first release](15-release.md) and the initial
[desktop app](12-desktop.md). The catalog is a client-side optimization.
Its absence must never block setup, upload, index browsing or recovery.
Keep the archive format and job journals independent of catalog state.

**Depends on** [04](04-local-cli.md), [06](06-aws-access.md), and
[09](09-restore.md). **Outcome.** A user can find a file across years of
archives without remembering its bucket, archive name, or storage class.

## Work

- [ ] Accept explicit local directories and S3 prefixes. Reuse any saved
  locations from [12](12-desktop.md). Keep user configuration outside
  the disposable catalog and resolve each location before synchronization.
- [ ] Expose synchronization and search through an optional service in
  `gaga-app`. Return paginated typed results with the source, entry path
  and pairing state. Keep the SQLite schema private.
- [ ] Discover sibling pairs recursively. For S3, paginate the entire
  prefix and filter final extensions locally. Track missing, unchecked,
  mismatched, and available pairs separately. Ignore staging objects.
- [ ] Build a private SQLite catalog from verified index structures.
  Preserve exact path bytes, source location, object version, archive UUID,
  and file metadata. Two copies of one archive can have different locations.
  Keep display search separate from exact format lookup.
- [ ] Map `gaga sync` and `gaga find` to the library. Fetch new or changed indexes,
  keep unchanged ones, and retire missing items only after a successful
  complete scan. Flag stale results during offline use.
- [ ] Send the archive URI and version to restore planning and status.
  Keep selected paths for later extraction in literal mode. Deleting the
  catalog must leave saved locations, archives, indexes and jobs intact.

## Acceptance

Scan two sources with duplicate paths, offline archives, a renamed pair,
and enough objects to force pagination. A repeat scan fetches no unchanged
index bodies. Interrupt a scan and verify prior results survive. Rebuild the
catalog from scratch and obtain the same results without reading cold data.
Use the typed location from a search result to plan a whole-object restore.
Verify that the correct version is selected and a filename containing
wildcards is extracted literally without parsing a display string.
