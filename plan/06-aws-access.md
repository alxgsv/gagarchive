# 06. Connect to S3 without copying credentials

**Depends on** [05](05-http.md). **Outcome.** The same S3 command works
on a personal computer and unattended on an AWS workload.

## Work

- [x] Add an optional S3 adapter using the AWS SDK for Rust. Accept a
  configured client or credential provider from a library user. By default use the
  [credential provider chain](https://docs.aws.amazon.com/sdk-for-rust/latest/dg/credproviders.html).
  Support EC2 instance roles, ECS task roles, and EKS workload credentials
  without an interactive sign-in or an installed AWS CLI.
- [x] Expose profile and region as per-client Application API options.
  Map `--profile` and `--region` to them. When a profile is selected explicitly,
  bind that profile's provider and fail clearly if it is unavailable. Never
  fall through to a different identity. Document environment precedence in
  automatic mode and show the effective account and role on request.
- [x] Support browser sign-in through [AWS Login](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sign-in.html)
  and [IAM Identity Center](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sso.html).
  Enable the relevant SDK providers. Return typed authentication errors
  to callers. Interactive clients can offer CLI-assisted sign-in. Store
  profile references, never keys or session tokens.
- [x] Implement S3 URI parsing, paginated listing, object metadata, version
  pinning, and signed range reads. Allow `gaga ls s3://bucket/photos.ggi`
  when `photos.gga` is cold. No operation here initiates restoration.

## Acceptance

- Exercise automatic role credentials without a home directory profile,
  named profiles, conflicting environment credentials, expired sessions,
  denied access, and a missing region against controlled providers.
- A noninteractive job with no credentials exits with actionable diagnostics
  without opening a browser or waiting for stdin. A role-backed job uses
  refreshed credentials during a long read.
- Local commands never contact AWS. Logs and configuration contain no
  secrets. The selected profile is isolated from other clients in-process.
- An embedded caller can inject a test provider, list an index, and handle
  expired credentials without changing environment variables or reading stdin.

## Implementation and checks

The [S3 API](../crates/gaga-app/src/s3/mod.rs) and [CLI](../docs/s3.md#reading-from-amazon-s3)
share the range planner from step 05. The client uses the SDK for signing,
credential caching and refresh. Both `whoami` and
[`init`](11-onboarding.md) request the caller's ARN.
Human operators can renew browser sessions with the AWS CLI.

[Library tests](../crates/gaga-app/tests/s3.rs) cover provider injection,
client isolation, refresh during a read, version changes, pagination,
cancellation, archive pairing and typed failures. [CLI tests](../crates/gaga-cli/tests/s3.rs)
use local endpoints for IMDSv2, container credentials, web identity,
IAM Identity Center, STS and S3. AWS Login uses a simulated cached session.
[Step 09](09-restore.md) adds simulated restore requests and version-specific
reads to the same fixtures. These tests never contact a live AWS account.
