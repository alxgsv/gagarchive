//! Same-account setup for general purpose buckets. Only an approved
//! CreateBucket plan can write. No bucket or profile settings are edited.

use super::{ArchiveClass, Identity, S3Client, S3Uri, run, sdk_error};
use crate::remote::unavailable;
use crate::{CancellationToken, Error, ErrorKind, Result};
use aws_sdk_s3::types::{BucketLocationConstraint, CreateBucketConfiguration};
use std::borrow::Cow;

/// An immutable view of the inspected destination. The storage classes
/// describe the client's upload defaults, not a bucket lifecycle rule.
#[derive(Clone, PartialEq, Eq)]
pub struct SetupLocation {
    pub identity: Identity,
    pub region: String,
    pub prefix: S3Uri,
    pub bucket_exists: bool,
    pub archive_class: ArchiveClass,
    pub index_class: ArchiveClass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupAction {
    UseExisting,
    CreateBucket,
}

/// Bound to the client that made the observations. Planning performs no I/O.
pub struct SetupInspection<'a> {
    client: Cow<'a, S3Client>,
    location: SetupLocation,
}

/// A single-use plan. Present its location, action and permissions before
/// calling [SetupPlan::apply]. Dropping a plan has no effect.
pub struct SetupPlan<'a> {
    inspection: SetupInspection<'a>,
    action: SetupAction,
}

impl S3Uri {
    /// Validate a setup destination before resolving AWS settings or credentials.
    pub fn validate_setup_prefix(&self) -> Result<()> {
        // Access point aliases and directory buckets can route requests
        // through other endpoints and authentication flows.
        if ["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3"]
            .iter()
            .any(|s| self.bucket().ends_with(s))
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "setup requires a general purpose S3 bucket",
            ));
        }
        if (!self.key().is_empty() && !self.key().ends_with('/'))
            || self.key().len() + "a.gga".len() > 1024
            || self.key().starts_with(".gaga/jobs/")
        {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "use a bucket or a prefix ending in / with space for archive names outside .gaga/jobs/",
            ));
        }
        Ok(())
    }
}

impl S3Client {
    /// Check STS identity, prefix listing and the existing bucket's region.
    /// No object contents, administrative settings or write probes are needed.
    pub fn inspect_setup<'a>(
        &'a self,
        prefix: &S3Uri,
        token: &CancellationToken,
    ) -> Result<SetupInspection<'a>> {
        token.check()?;
        prefix.validate_setup_prefix()?;
        let region = self
            .s3
            .get()?
            .config()
            .region()
            .ok_or_else(|| unavailable("missing setup region"))?;
        let identity = self.identity()?;
        if identity.account.len() != 12
            || !identity.account.bytes().all(|b| b.is_ascii_digit())
            || identity.arn.is_empty()
        {
            return Err(unavailable("invalid AWS caller identity"));
        }

        token.check()?;
        let bucket_exists = run(async {
            // A bare 404 (especially from HEAD) is ambiguous. Require the
            // specific S3 error before offering a create operation.
            match self
                .s3
                .get()?
                .list_objects_v2()
                .bucket(prefix.bucket())
                .expected_bucket_owner(&identity.account)
                .prefix(prefix.key())
                .max_keys(1)
                .send()
                .await
            {
                Ok(_) => Ok(true),
                Err(e)
                    if e.raw_response().is_some_and(|r| r.status().as_u16() == 404)
                        && e.as_service_error().is_some_and(|e| e.is_no_such_bucket()) =>
                {
                    Ok(false)
                }
                Err(e) => Err(sdk_error(e)),
            }
        })?;
        token.check()?;
        if bucket_exists {
            let head = run(async {
                self.s3
                    .get()?
                    .head_bucket()
                    .bucket(prefix.bucket())
                    .expected_bucket_owner(&identity.account)
                    .send()
                    .await
                    .map_err(sdk_error)
            })?;
            if head.bucket_region() != Some(region.as_ref()) {
                return Err(unavailable(
                    "cannot verify the bucket region. Check the configured AWS region",
                ));
            }
        }
        token.check()?;
        Ok(SetupInspection {
            client: Cow::Borrowed(self),
            location: SetupLocation {
                prefix: prefix.clone(),
                identity,
                region: region.as_ref().to_owned(),
                bucket_exists,
                archive_class: ArchiveClass::default(),
                index_class: ArchiveClass::Standard,
            },
        })
    }
}

impl<'a> SetupInspection<'a> {
    pub fn location(&self) -> &SetupLocation {
        &self.location
    }

    /// Never infer permission to create from a missing bucket.
    pub fn plan(self, action: SetupAction) -> Result<SetupPlan<'a>> {
        match (action, self.location.bucket_exists) {
            (SetupAction::UseExisting, false) => {
                return Err(Error::new(
                    ErrorKind::NotFound,
                    "bucket does not exist. Check its name or explicitly plan creation",
                ));
            }
            (SetupAction::CreateBucket, true) => return Err(bucket_exists()),
            (SetupAction::CreateBucket, false) => {
                // CreateBucket is not create-only in us-east-1. Even a
                // last-moment recheck cannot prevent an ACL reset in a race.
                if self.location.region == "us-east-1" {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "create the bucket manually in us-east-1 to avoid ACL resets, then check it as an existing bucket",
                    ));
                }
                let name = self.location.prefix.bucket();
                if ["xn--", "sthree-", "amzn-s3-demo-"]
                    .iter()
                    .any(|p| name.starts_with(p))
                    || name.ends_with("-an")
                {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "choose an unreserved general purpose bucket name",
                    ));
                }
            }
            (SetupAction::UseExisting, true) => {}
        }
        Ok(SetupPlan {
            inspection: self,
            action,
        })
    }
}

fn bucket_exists() -> Error {
    Error::new(
        ErrorKind::AlreadyExists,
        "bucket name already in use. Check the destination again",
    )
}

impl SetupPlan<'_> {
    /// Keep a reviewed plan across UI events without losing the original
    /// SDK client, credential provider, or the identity checked by apply.
    pub fn into_owned(self) -> SetupPlan<'static> {
        SetupPlan {
            inspection: SetupInspection {
                client: Cow::Owned(self.inspection.client.into_owned()),
                location: self.inspection.location,
            },
            action: self.action,
        }
    }

    pub fn location(&self) -> &SetupLocation {
        self.inspection.location()
    }

    pub fn action(&self) -> SetupAction {
        self.action
    }

    /// Permissions for inspection and application only. A successful check
    /// does not establish that uploads, cleanup or restoration are permitted.
    pub fn required_permissions(&self) -> &'static [&'static str] {
        match self.action {
            SetupAction::UseExisting => &["s3:ListBucket"],
            SetupAction::CreateBucket => &["s3:ListBucket", "s3:CreateBucket"],
        }
    }

    /// Recheck the approved identity and destination before a single create
    /// request. On a lost response, inspect again to determine the outcome.
    pub fn apply(self, token: &CancellationToken) -> Result<()> {
        token.check()?;
        if self.action == SetupAction::UseExisting {
            return Ok(());
        }
        let client = &self.inspection.client;
        let location = self.location();
        let current = client.inspect_setup(&location.prefix, token)?;
        if current.location() != location {
            return Err(Error::new(
                ErrorKind::SourceChanged,
                "AWS identity or bucket changed. Review a new plan",
            ));
        }
        let config = CreateBucketConfiguration::builder()
            .location_constraint(BucketLocationConstraint::from(location.region.as_str()))
            .build();
        let once = aws_sdk_s3::config::Builder::new()
            .retry_config(aws_config::retry::RetryConfig::disabled());
        token.check()?;
        run(async {
            client
                .s3
                .get()?
                .create_bucket()
                .bucket(location.prefix.bucket())
                .create_bucket_configuration(config)
                .customize()
                .config_override(once)
                .send()
                .await
                .map_err(|e| {
                    if e.as_service_error().is_some_and(|e| {
                        e.is_bucket_already_exists() || e.is_bucket_already_owned_by_you()
                    }) {
                        bucket_exists()
                    } else {
                        sdk_error(e)
                    }
                })?;
            Ok(())
        })
    }
}
