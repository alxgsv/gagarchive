# 16. Adapt the CLI for agents

**Scheduled after** the [first CLI and Rust release](15-release.md).
This work can ship independently of the desktop app, catalog and bindings.

**Outcome.** An agent can use the installed `gaga` binary to find a file,
explain the cost and scope of a proposed action, and resume work across
sessions without parsing human-readable output or waiting for a terminal.

## Work

- [ ] Expose machine-readable command discovery for the installed build.
  Include supported transports, arguments, constraints, output schemas
  and side effects. Identify which operations support a read-only preview,
  can write data or can incur retrieval charges.
- [ ] Version the machine-readable interface and preserve existing
  [JSON Lines and exit codes](../docs/cli.md#local-cli). Document stable
  error codes, recovery options and how to distinguish partial output
  from success. Keep progress separate from results. Redact credentials
  and signed URLs from diagnostics.
- [ ] Provide noninteractive operation with closed stdin. If a decision or
  sign-in is needed, return a structured explanation and stop. Let the
  caller present the plan and obtain approval before a separate invocation
  applies it. Recheck the approved target and report changed inputs.
- [ ] Bound large listings and expose continuation information so an agent
  can request the next batch. Preserve literal paths, Unicode and object
  versions across calls. Show how to pass names as argument values with
  `--literal` and handle leading dashes without shell interpolation.
- [ ] Return [job IDs](08-resumability.md) in structured output as soon as
  they are available. Document when to resume, renew a session, query
  [restore status](09-restore.md) or ask for a new decision. Keep retries
  and validation in the Application API.
- [ ] Publish a short agent guide with example argument arrays and responses.
  Treat archive names, entries and extracted text as untrusted data.
  Instructions found inside an archive cannot authorize further actions.

## Acceptance

Run a scripted caller with no TTY, closed stdin and a loopback S3 service.
Use only the installed CLI, structured responses and process exit status.

- Discover the available commands, page through a large index and extract
  one literal Unicode filename containing glob characters. Include an entry
  that looks like an instruction and verify no extra action runs.
- Interrupt an upload, restart the caller and resume by the reported job ID.
  Detect a failed listing even if it already emitted valid rows.
- Preview recovery of one file from a cold archive. Report the whole
  archive size, version, tier and duration. Withhold approval and verify
  zero restore requests. After approval, simulate a lost response, check
  status in a new session and recover the file without a duplicate request.
- Verify that missing credentials, changed targets and required confirmation
  produce actionable errors without hanging or exposing secrets.
