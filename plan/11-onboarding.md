# 11. Guide a personal user through AWS setup

**Depends on** [06](06-aws-access.md), [07](07-direct-s3.md),
[08](08-resumability.md) and [09](09-restore.md).

**Outcome.** A first-time user can set up an archive location without
placing long-lived AWS keys in a shell profile.

**First release.** Use a bucket, prefix, region and optional AWS profile
directly. Discover indexes with `gaga objects --indexes-only` and browse
one with `gaga ls`. Setup requires no source registry or catalog.

## Manual setup

- [x] Write a [walkthrough](../docs/aws-setup.md) for creating and securing
  an account, choosing a region, creating a private bucket and granting
  scoped access. Include an existing-bucket path and instructions for a
  role-backed AWS machine.
- [x] Document temporary browser login and IAM Identity Center setup,
  checking account identity, renewing access, and diagnosing denied
  operations. Show how to use an existing profile without changing it.
- [x] Separate provisioning permissions from
  [daily access](../docs/aws-daily-policy.json) to a chosen prefix.
  Include index discovery, upload recovery, restore, and scoped
  cleanup of staging objects. Document optional encryption-key permissions.
  Avoid requiring bucket administration or deletion of published archives
  for routine use.
- [x] Explain storage, request, retrieval, and transfer charges, retention
  terms, and the tradeoff between archive size and restore cost. Explain
  how incomplete-upload cleanup affects the recovery window. Show how to
  preview with `restore --dry-run`, authorize
  [`s3:RestoreObject`](../docs/aws-restore-policy.json) separately, then
  check `status` and extract files with quoted globs or `--literal`.

## Guided setup

- [ ] Expose separate inspect, plan, and apply operations in the Application
  API. Return account, region, prefix, storage classes, configuration changes,
  and required permissions as structured data. Preserve unrelated settings.
  Apply only the changes in the approved plan.
- [ ] Build the optional `gaga init` wizard over these calls for existing
  or new buckets. Let interactive clients present the plan and ask for
  confirmation. An unattended caller can request a read-only check.

## Acceptance

The [CLI test](../crates/gaga-cli/tests/upload.rs) runs the first backup
against loopback S3 with a simulated workload role, checks index discovery
and offline listing, then compares the extracted bytes with the original.
It does not evaluate IAM policies. Separately, follow the guide from a
clean local configuration in a private test account to validate permissions.

Test the wizard with a simulated account, including denied provisioning,
an existing bucket, and cancellation.
The same inputs produce the same plan through the library and the wizard.
The preview makes no changes. A routine operator can use an existing
bucket and prefix without permission to create or configure buckets.
