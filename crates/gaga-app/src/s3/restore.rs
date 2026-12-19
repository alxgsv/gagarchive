//! S3 owns the restore lifecycle. No local job or detached index is required.
use super::{
    ObjectMetadata, S3Client, S3Uri,
    auth::{request_error, run},
};
use crate::{Error, ErrorKind, Result, remote::unavailable};
use aws_sdk_s3::{
    error::ProvideErrorMetadata,
    types::{GlacierJobParameters, RestoreRequest, Tier},
};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestoreTier {
    #[default]
    Bulk,
    Standard,
}
impl RestoreTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bulk => "bulk",
            Self::Standard => "standard",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RestoreOptions {
    pub tier: RestoreTier,
    pub days: i32,
}
impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            tier: RestoreTier::Bulk,
            days: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreState {
    Online,
    Cold,
    Restoring,
    Restored,
    Expired,
}
impl RestoreState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Cold => "cold",
            Self::Restoring => "restoring",
            Self::Restored => "restored",
            Self::Expired => "expired",
        }
    }
    pub fn available(self) -> bool {
        matches!(self, Self::Online | Self::Restored)
    }
}

#[derive(Clone, Debug)]
pub struct RestoreStatus {
    pub object: ObjectMetadata,
    pub state: RestoreState,
    pub expires_at: Option<SystemTime>,
}

impl RestoreStatus {
    /// Expiration in the HTTP date format returned by S3.
    pub fn expiration(&self) -> Option<String> {
        self.expires_at.map(httpdate::fmt_http_date)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreAction {
    WouldRequest,
    Accepted,
    AlreadyInProgress,
    AlreadyAvailable,
}

/// The metadata snapshot is from just before the decision. After acceptance,
/// poll restore_status for the current state and expiration.
#[derive(Clone, Debug)]
pub struct RestorePlan {
    pub before: RestoreStatus,
    pub options: RestoreOptions,
    pub action: RestoreAction,
}

impl RestorePlan {
    /// Whole-object bytes covered by a new request, excluding existing restores.
    pub fn restore_bytes(&self) -> u64 {
        match self.action {
            RestoreAction::WouldRequest | RestoreAction::Accepted => self.before.object.size,
            _ => 0,
        }
    }
}

fn classify(object: ObjectMetadata, now: SystemTime) -> Result<RestoreStatus> {
    use RestoreState::*;
    let bad = || unavailable("unrecognized S3 restore metadata. Check the object with gaga head");
    let mut expires_at = None;
    let state = match object.storage_class.as_str() {
        "DEEP_ARCHIVE" | "GLACIER" => match object.restore.as_deref().map(str::trim) {
            None => Cold,
            Some("ongoing-request=\"true\"") => Restoring,
            Some(header) => {
                // The HTTP date itself contains a comma.
                let date = header
                    .strip_prefix("ongoing-request=\"false\",")
                    .and_then(|s| s.trim().strip_prefix("expiry-date=\""))
                    .and_then(|s| s.strip_suffix('"'))
                    .ok_or_else(bad)?;
                let expiry = httpdate::parse_http_date(date).map_err(|_| bad())?;
                expires_at = Some(expiry);
                if expiry > now { Restored } else { Expired }
            }
        },
        "INTELLIGENT_TIERING" if object.archive_status.is_some() || object.restore.is_some() => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "archived Intelligent-Tiering objects require a different restore request",
            ));
        }
        "STANDARD"
        | "STANDARD_IA"
        | "ONEZONE_IA"
        | "REDUCED_REDUNDANCY"
        | "INTELLIGENT_TIERING"
        | "GLACIER_IR"
        | "EXPRESS_ONEZONE"
        | "OUTPOSTS" => Online,
        _ => return Err(bad()),
    };
    Ok(RestoreStatus {
        object,
        state,
        expires_at,
    })
}

impl S3Uri {
    /// Validate the target before initializing any AWS providers.
    pub fn validate_restore_target(&self, version: Option<&str>) -> Result<()> {
        if !self.key().ends_with(".gga") || version == Some("") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "expected a .gga object and a nonempty version ID if supplied",
            ));
        }
        Ok(())
    }
}

impl S3Client {
    /// Check one archive with HEAD only. An unavailable object returns an
    /// error instead of being treated as a candidate for a paid operation.
    pub fn restore_status(&self, archive: &S3Uri, version: Option<&str>) -> Result<RestoreStatus> {
        archive.validate_restore_target(version)?;
        let object = self.head_version(archive, version)?;
        classify(object, SystemTime::now())
    }

    /// Read-only estimate for a whole archive. No payload or index is read.
    pub fn plan_restore(
        &self,
        archive: &S3Uri,
        version: Option<&str>,
        options: RestoreOptions,
    ) -> Result<RestorePlan> {
        if options.days < 1 {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "restore duration must be positive",
            ));
        }
        let before = self.restore_status(archive, version)?;
        let action = match before.state {
            RestoreState::Cold | RestoreState::Expired => RestoreAction::WouldRequest,
            RestoreState::Restoring => RestoreAction::AlreadyInProgress,
            RestoreState::Online | RestoreState::Restored => RestoreAction::AlreadyAvailable,
        };
        Ok(RestorePlan {
            before,
            options,
            action,
        })
    }

    /// Explicitly request a potentially billable temporary copy. Recheck
    /// status on every invocation and never renew an available copy.
    pub fn restore(
        &self,
        archive: &S3Uri,
        version: Option<&str>,
        options: RestoreOptions,
        token: &crate::CancellationToken,
    ) -> Result<RestorePlan> {
        token.check()?;
        let plan = self.plan_restore(archive, version, options)?;
        self.submit_restore(archive, version, plan, token, || {})
    }

    /// Submit only if the object still matches the user's reviewed estimate.
    /// Pass the original version argument separately from the observed metadata.
    /// The callback runs after the final HEAD and only when about to send POST,
    /// so a client can save recovery information before a potentially lost reply.
    /// An unversioned bucket cannot prevent replacement after the final HEAD.
    pub fn restore_checked(
        &self,
        archive: &S3Uri,
        requested_version: Option<&str>,
        reviewed: &ObjectMetadata,
        options: RestoreOptions,
        token: &crate::CancellationToken,
        before_submit: impl FnOnce(),
    ) -> Result<RestorePlan> {
        token.check()?;
        let version = super::pinned_version(requested_version, reviewed.version_id.as_deref());
        let plan = self.plan_restore(archive, version, options)?;
        let current = &plan.before.object;
        if current.version_id != reviewed.version_id
            || current.etag != reviewed.etag
            || current.size != reviewed.size
            || current.storage_class != reviewed.storage_class
        {
            return Err(crate::remote::changed());
        }
        self.submit_restore(archive, version, plan, token, before_submit)
    }

    fn submit_restore(
        &self,
        archive: &S3Uri,
        requested_version: Option<&str>,
        mut plan: RestorePlan,
        token: &crate::CancellationToken,
        before_submit: impl FnOnce(),
    ) -> Result<RestorePlan> {
        token.check()?;
        if plan.action != RestoreAction::WouldRequest {
            return Ok(plan);
        }
        let options = plan.options;
        let tier = match options.tier {
            RestoreTier::Bulk => Tier::Bulk,
            RestoreTier::Standard => Tier::Standard,
        };
        let request = RestoreRequest::builder()
            .days(options.days)
            .glacier_job_parameters(
                GlacierJobParameters::builder()
                    .tier(tier)
                    .build()
                    .map_err(|_| Error::new(ErrorKind::Unsupported, "invalid retrieval tier"))?,
            )
            .build();
        // A lost response may hide a successful billable operation. Only
        // the next explicit restore may submit again, after another HEAD.
        let config = aws_sdk_s3::config::Builder::new()
            .retry_config(aws_config::retry::RetryConfig::disabled());
        let version =
            super::pinned_version(requested_version, plan.before.object.version_id.as_deref());
        plan.action = run(async {
            before_submit();
            let response = self
                .s3
                .get()?
                .restore_object()
                .bucket(archive.bucket())
                .key(archive.key())
                .set_version_id(version.map(str::to_owned))
                .restore_request(request)
                .customize()
                .config_override(config)
                .send()
                .await;
            match response {
                Ok(_) => Ok(RestoreAction::Accepted),
                Err(e)
                    if e.as_service_error().and_then(|e| e.code())
                        == Some("RestoreAlreadyInProgress") =>
                {
                    Ok(RestoreAction::AlreadyInProgress)
                }
                Err(e) => Err(request_error(e, version.is_some())),
            }
        })?;
        Ok(plan)
    }
}
