# Your first Gagarchive backup in Amazon S3

Use a private bucket and a tiny S3 Standard archive to test a complete
backup and retrieval. You can verify the result immediately. S3 requests
and storage can incur charges even for this test. Keep your originals
while S3 support is experimental.

You need the [default Unix build of `gaga`](../CONTRIBUTING.md) on your
`PATH`. The examples use a POSIX shell. No step requires creating an AWS
access key or saving secrets in your shell profile.

- **New account** — start with [account setup](#1-secure-the-account).
- **Existing bucket** — [check its settings](#2-choose-a-private-bucket)
  with its owner. Skip creation and keep existing settings.
- **Already granted access** — get the account ID, bucket, region and
  allowed prefix from the owner. Go to [sign-in](#4-choose-one-way-to-sign-in).

## 1. Secure the account

1. For a standalone account, follow [AWS advanced sign-up](https://docs.aws.amazon.com/accounts/latest/reference/getting-started.html)
   in a browser. Use an email address you can recover, verify it, choose
   a unique password and complete the contact, payment and phone checks.
   Review the account and support plans and wait for activation.
   Plan for ongoing access before storing long-term backups. The
   [Free account plan](https://docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/free-tier-plans.html)
   expires and the account closes if you have not upgraded.
2. [Protect the root user](https://docs.aws.amazon.com/IAM/latest/UserGuide/root-user-best-practices.html)
   with multi-factor authentication (MFA). Register a backup device and
   protect the email account too. Keep root credentials out of `gaga`.

Choose one route for administrative access.

- **IAM Identity Center.** Review [Enable with AWS Organizations](https://docs.aws.amazon.com/singlesignon/latest/userguide/enable-identity-center.html)
   first. This creates an organization for a standalone account. Joining
   Organizations [automatically upgrades a Free plan to Paid](https://docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/free-tier-plans.html).
   If you choose this path, enable the organization instance and follow
   the [Identity Center administrator tutorial](https://docs.aws.amazon.com/singlesignon/latest/userguide/quick-start-default-idc.html).
   You can assign the same user a separate daily permission set in step 3.
- **Standalone account.** With the advanced sign-up experience, you can
   use [IAM console users](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_users_create.html)
   where federation is unavailable. Under **IAM → User groups → Create group**,
   [create a group](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_groups_create.html)
   for provisioning with [full administrator access](https://docs.aws.amazon.com/aws-managed-policy/latest/reference/AdministratorAccess.html).
   Under **Users → Create user**, enable console access for the administrator,
   add only that user to the group and
   [assign MFA](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_credentials_mfa_enable_virtual.html).
   Skip access key creation.

Sign out of root. Use the provisioning administrator for the next two
sections and the daily identity for the backup.

## 2. Choose a private bucket

**New bucket.** In the [S3 console](https://console.aws.amazon.com/s3/),
choose a region near your data that meets your residency requirements.
Check [S3 pricing](https://aws.amazon.com/s3/pricing/) for that region
and for Glacier Deep Archive before committing to it.

1. Choose **General purpose buckets → Create bucket**. Confirm the region
   and choose a unique name without personal information. Record the exact
   name and region code, such as `eu-west-1`.
2. Keep **Bucket owner enforced** (ACLs disabled) and **Block all public
   access**. Use the default S3-managed encryption (SSE-S3) for this example.
3. Decide whether to enable versioning. Keeping old versions can help
   recover from overwrites and incurs storage charges. Choose **Create
   bucket**. You can write to `archives/` without creating a folder first.
   See [AWS bucket creation options](https://docs.aws.amazon.com/AmazonS3/latest/userguide/create-bucket-overview.html).

**Existing bucket.** Confirm the region, encryption, public access,
versioning and lifecycle rules with the owner. Keep `.ggi` indexes and
`.gaga/jobs/` staging objects immediately readable. Check for rules that
expire them or prevent staging cleanup. A completed stage can be the
only available index while its archive is cold.

**Prefer a dedicated bucket.** The policy below lets the operator list
names across the bucket. All writers also share the staging area at the
bucket root. Use separate buckets for mutually untrusted writers.

### Create a bucket with gaga

Skip this section if you already have a bucket. For a new bucket you
can use a provisioning profile instead of the console. Follow
[sign-in](#4-choose-one-way-to-sign-in) for that identity first. Grant
`s3:ListBucket` and `s3:CreateBucket` on the chosen bucket ARN to the
provisioner. Leave creation rights out of daily access.

Choose a unique [general purpose bucket name](https://docs.aws.amazon.com/AmazonS3/latest/userguide/bucketnamingrules.html)
in the shared namespace. Replace the example name, profile and region.
In **us-east-1**, create the bucket in the console. Repeating
[CreateBucket](https://docs.aws.amazon.com/AmazonS3/latest/API/API_CreateBucket.html)
there can reset ACLs on an existing bucket, so `gaga` only checks existing
buckets in that region.

```sh
destination=s3://example-gaga-backup/archives/
gaga init "$destination" --profile provision --region eu-west-1 --create-bucket --dry-run --json
```

Check the account, role ARN, region and name in the `setup_plan` row.
The only planned change should be `create_bucket`. The displayed storage
classes are upload defaults. They do not configure lifecycle rules.
If everything matches, run the interactive command.

```sh
gaga init "$destination" --profile provision --region eu-west-1 --create-bucket
```

Review the fresh plan. Type the exact bucket name to confirm or press
Enter to cancel. The CLI rechecks the caller and destination, then sends
one creation request using S3's private defaults. It creates no objects
or IAM grants. If the response is lost, run `gaga init` without
`--create-bucket` to check the outcome. Continue with daily access below.

## 3. Grant daily access

Start with the [daily IAM policy](aws-daily-policy.json) for a same-account
identity in the standard AWS partition. Replace **every** occurrence of
`example-gaga-backup` with the bucket name. If you choose a different
prefix, replace `archives/` throughout the policy and commands. Keep
`.gaga/jobs/` at the root. These are identity policies, so attach them to
the operator through one of the following routes.

- **IAM Identity Center** — use an [organization instance](https://docs.aws.amazon.com/singlesignon/latest/userguide/getting-started.html)
  for AWS account access. In **Permission sets → Create permission set**,
  [create a custom permission set](https://docs.aws.amazon.com/singlesignon/latest/userguide/howtocreatepermissionset.html)
  named `GagaDaily` with the edited JSON as its inline policy. Under
  **AWS accounts**, select the account and [assign the user or group](https://docs.aws.amazon.com/singlesignon/latest/userguide/assignusers.html)
  this permission set. Record the access portal URL and Identity Center region.
- **IAM role or group** — in **IAM → Policies → Create policy → JSON**,
  [paste the edited policy](https://docs.aws.amazon.com/IAM/latest/UserGuide/access_policies_create-console.html),
  review it and name it `GagaDaily`. Under **Roles** or **User groups**,
  select the daily identity and attach `GagaDaily` under **Permissions**.
  For a workload, choose the role that runs the backup.
- **Browser login for an IAM console identity** — for a new standalone
  setup, use the administrator to create a separate daily group with
  `GagaDaily` and an MFA-protected console user in that group. Skip
  access keys. For both new and existing browser users, also attach
  [`SignInLocalDevelopmentAccess`](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sign-in.html)
  to the daily IAM user, group or role. Ensure MFA is enabled. This grant
  enables CLI sign-in and supplies no archive access on its own.

### What the policy permits

| Scope | Why it is needed |
| --- | --- |
| Bucket-wide `s3:ListBucket` | Discover indexes and distinguish missing keys during upload checks. Without it, [HeadObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html) can return 403 for a missing key. A condition requiring a list prefix can break these checks. |
| `archives/*.gga`, `archives/*.ggi` and `.gaga/jobs/*/index.stage` | Read metadata, bytes and pinned versions, write objects, list a job's parts, and abort an incomplete upload. |
| Staged indexes only | Delete a stage or its exact version after publication or cancellation. |

See the [S3 permissions by operation](https://docs.aws.amazon.com/AmazonS3/latest/userguide/using-with-s3-policy-actions.html).
The daily policy grants no bucket administration, published object deletion
or restore requests. `gaga` checks for conflicts, but `s3:PutObject` also
allows other clients to overwrite keys. Review other grants on the identity.

For a customer-managed KMS key, ask the key owner to authorize
`kms:GenerateDataKey` and `kms:Decrypt` on the specific key through the
key policy and applicable IAM permissions. Multipart writes and
[checksum-enabled metadata reads](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html)
need access to the key. Check whether the bucket requires explicit
encryption headers. The uploader relies on bucket defaults.

## 4. Choose one way to sign in

**Existing profile.** Skip login setup. Use its current name in the next
section. If the session has expired, renew it using its original provider.

**IAM Identity Center.** With [AWS CLI v2](https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html),
choose an unused profile name. Run the first command once. Supply the
access portal URL and Identity Center region (which can differ from the
bucket region). Select the intended account and `GagaDaily`. Use the
second command to [renew the session](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sso.html).

```sh
aws configure sso --profile backup
aws sso login --profile backup
```

**AWS Login.** With [AWS CLI 2.32.0 or newer](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sign-in.html)
and the sign-in permission above, choose an unused profile name and
authorize the daily identity in the browser. Repeat to renew.

```sh
aws login --profile backup
```

**On AWS.** Use an EC2 instance profile, ECS task role or EKS workload
identity. Skip the AWS CLI and browser. Omit `--profile` and check for
unexpected environment credentials or shared profiles earlier in the
[SDK credential chain](https://docs.aws.amazon.com/sdk-for-rust/latest/dg/credproviders.html).

## 5. Check the identity and destination

In one shell, set your own values. Set `profile=''` for a workload role.
The helper passes the same options to every remote command. An explicit
profile selects only that profile and its configured credential sources.

```sh
bucket=example-gaga-backup
region=eu-west-1
profile=backup

gaga_backup() {
    if [ -n "$profile" ]; then
        command gaga --region "$region" --profile "$profile" "$@"
    else
        command gaga --region "$region" "$@"
    fi
}
gaga_backup whoami
```

Stop if the account ID or principal ARN is unexpected. For a bucket in
the same account, check the prefix before uploading. This uses
[ListObjectsV2](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html)
with a one-key limit and [HeadBucket](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadBucket.html)
with the expected owner. It checks region and listing access. Verify
privacy, lifecycle rules and write access separately.

```sh
gaga_backup init "s3://$bucket/archives/" --dry-run
```

To find existing indexes, list the prefix. An empty result with exit
status zero is fine. A large prefix can require multiple requests.

```sh
gaga_backup objects "s3://$bucket/archives/" --indexes-only
```

## 6. Verify a small backup

Use a fresh directory. Stop on any error. Keep the source unchanged
until the upload completes. The preview builds a local inventory and
sends no S3 requests, so it cannot verify write access.

```sh
mkdir -m 700 gaga-first-run &&
    cd gaga-first-run &&
    mkdir input &&
    printf 'My first archive\n' > input/hello.txt
```

After the setup succeeds, preview the upload in `gaga-first-run`.

```sh
base="s3://$bucket/archives/check-$(date -u +%Y%m%dT%H%M%SZ)"
gaga_backup pack ./input -o "$base.gga" --storage-class STANDARD --dry-run
```

Check the destination and storage class. **The next command writes to
S3 and incurs normal requests and storage charges.** Use Standard on
both commands because the default archive class is Deep Archive.

```sh
gaga_backup pack ./input -o "$base.gga" --storage-class STANDARD --resumable
gaga_backup objects "s3://$bucket/archives/" --indexes-only
gaga_backup ls "$base.ggi" '*.txt'
gaga_backup status "$base.gga" --json
```

Expect the new `.ggi`, a listing containing `hello.txt` and an available
archive. Save the embedded index locally while the archive is readable.
The local listing works with the network disconnected. Reconnect for
extraction and compare the verified file with the original.

```sh
gaga_backup index "$base.gga" -o ./offline.ggi
gaga ls ./offline.ggi
gaga_backup extract "$base.gga" --index-url "$base.ggi" --literal hello.txt -o ./restored
cmp input/hello.txt restored/hello.txt
```

`cmp` exits silently with status zero for identical bytes. To clean up,
ask the bucket owner to remove just the two test objects named by
`$base.gga` and `$base.ggi`, including test versions if appropriate.
Keep the daily access policy unchanged.

## 7. Plan for interruptions and cold storage

- **Interrupted upload.** Keep the private jobs directory and source.
  Run `gaga jobs --json`, renew access if needed and run
  `gaga_backup resume JOB_ID` with the reported ID. If the journal is
  lost after archive publication, list `gaga_backup objects "s3://$bucket/.gaga/jobs/"`
  and follow [staged index recovery](../README.md#recover-an-index-without-a-local-journal).
- **Incomplete parts.** Parts incur storage charges until completion or
  abort. Set any [lifecycle abort rule](https://docs.aws.amazon.com/AmazonS3/latest/userguide/mpu-abort-incomplete-mpu-lifecycle-config.html)
  longer than the largest expected upload plus downtime. Days count from
  initiation, including time spent uploading. A rule can affect existing
  uploads. Once parts are removed they cannot be reused.
- **Archive size.** Deep Archive has a 180-day minimum storage charge.
  Early deletion or replacement can incur a charge for the remaining
  days. Budget for Standard indexes, requests, retrieval by tier and
  volume, temporary copies and data transfer out. Check
  [regional rates](https://aws.amazon.com/s3/pricing/). Group files you
  expect to recover together. Retrieving one file requires restoring the
  whole `.gga` first. Smaller archives reduce the size of that restore
  at the cost of more objects and requests.

For a real backup, choose a fresh key and repeat the preview and upload
with `--storage-class DEEP_ARCHIVE`. Browse the Standard sibling directly.
For an offline copy, download that `.ggi` with an authorized S3 client.
Rebuilding it from a cold `.gga` requires restoring the archive first.

## 8. Restore only when needed

Set `base` to an existing archive location without the extension. Find
the file in the index and preview the full archive size and state.
The preview makes a metadata request and never starts a restore.

```sh
base="s3://$bucket/archives/photos"
gaga_backup ls "$base.ggi" '2024/**/*.jpg'
gaga_backup restore "$base.gga" --dry-run --tier bulk --days 1
```

**A restore can incur retrieval and temporary storage charges.** If the
archive is cold and you accept the cost, have the administrator add the
[restore grant](aws-restore-policy.json) to the daily permissions for
the approved operator, replacing the bucket and prefix as before. For
a dedicated Identity Center permission set such as `GagaRestore`, include
both policies' statements in one `Statement` array and assign that set
to the operator. Scope the grant to a single key when practical.

**If you use a separate permission set**, the daily profile still selects
`GagaDaily`. Configure a second profile once, selecting the same account
and `GagaRestore` in the wizard. On later visits, renew that profile with
`aws sso login --profile backup-restore` instead of configuring it again.

```sh
aws configure sso --profile backup-restore
```

In the shell where you defined `gaga_backup`, switch profiles and verify
the account and role ARN before submitting the request. Skip this switch
if your current identity already has the approved grant.

```sh
daily_profile="$profile"
profile=backup-restore
gaga_backup whoami
```

Only then submit the [restore request](https://docs.aws.amazon.com/AmazonS3/latest/API/API_RestoreObject.html).

```sh
gaga_backup restore "$base.gga" --tier bulk --days 1
```

If you switched profiles, run `profile="$daily_profile"` to return to
daily permissions. Check again later. Once `available` is true, extract the exact file.
For a versioned archive, use the same `--version-id` on the preview,
restore, status and extraction to follow that version.

```sh
gaga_backup status "$base.gga" --json
```

```sh
gaga_backup extract "$base.gga" --literal '2024/birthday.jpg' -o ./photos
```

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Credentials unavailable or expired | Renew the selected session or verify the workload role. Repeat `whoami` with the same options. |
| Region or redirect error | Use the bucket's region code, even if sign-in used another region. |
| Listing succeeds but upload fails with 403 | Check both final keys, the root staging path, metadata permissions, bucket policy and KMS key. A failed metadata check cannot prove a name is free. |
| Restore preview succeeds but submission is denied | Check the separate restore grant on the exact archive. |
| Archive is cold or restoring | Browse the sibling index. Wait for an available copy before extracting. |
