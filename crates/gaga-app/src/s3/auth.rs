use super::{AwsOptions, ProcessLocal, S3Client};
use crate::remote::{changed, unavailable};
use crate::{Error, ErrorKind, Result};
use aws_config::{BehaviorVersion, Region, SdkConfig};
use aws_credential_types::provider::{ProvideCredentials, error::CredentialsError};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use std::error::Error as StdError;
use std::fmt;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::runtime::Runtime;

/// A safe, typed cause. Raw SDK errors can contain headers and credentials.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AwsError {
    MissingRegion,
    Credentials,
    ExpiredSession,
    AccessDenied,
    RestoreRequired,
}

impl AwsError {
    pub fn from_error(error: &Error) -> Option<Self> {
        error.source()?.downcast_ref::<Self>().copied()
    }

    fn failure(self) -> Error {
        let message = match self {
            Self::MissingRegion => {
                "AWS region missing. Set --region or configure a region in the AWS profile"
            }
            Self::Credentials => {
                "AWS credentials unavailable. Check the profile or workload role, or renew with aws login or aws sso login"
            }
            Self::ExpiredSession => {
                "AWS session expired. Renew the selected profile with aws login or aws sso login, or refresh workload credentials"
            }
            Self::AccessDenied => {
                "AWS access denied. Check the caller identity with gaga whoami and the permissions for this operation"
            }
            Self::RestoreRequired => {
                "S3 object is archived. Use its .ggi for listing or restore the archive before reading"
            }
        };
        unavailable(message).with_source(self)
    }
}
impl fmt::Display for AwsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl StdError for AwsError {}

pub(super) fn sdk_error<E: ProvideErrorMetadata + StdError + 'static>(error: SdkError<E>) -> Error {
    request_error(error, false)
}

pub(super) fn request_error<E: ProvideErrorMetadata + StdError + 'static>(
    error: SdkError<E>,
    pinned: bool,
) -> Error {
    let status = error.raw_response().map(|r| r.status().as_u16());
    let code = error.as_service_error().and_then(|e| e.code());
    match code {
        Some(
            "ExpiredToken" | "ExpiredTokenException" | "TokenRefreshRequired" | "RequestExpired",
        ) => return AwsError::ExpiredSession.failure(),
        Some(
            "InvalidAccessKeyId"
            | "InvalidClientTokenId"
            | "InvalidToken"
            | "SignatureDoesNotMatch"
            | "UnrecognizedClientException",
        ) => return AwsError::Credentials.failure(),
        Some("AccessDenied" | "AccessDeniedException") => return AwsError::AccessDenied.failure(),
        Some("InvalidObjectState") => return AwsError::RestoreRequired.failure(),
        Some("PreconditionFailed" | "NoSuchVersion") if pinned => return changed(),
        _ => {}
    }
    let mut cause = error.source();
    while let Some(source) = cause {
        if source.is::<CredentialsError>() {
            return AwsError::Credentials.failure();
        }
        cause = source.source();
    }
    match status {
        Some(401) => AwsError::Credentials.failure(),
        Some(403) => AwsError::AccessDenied.failure(),
        Some(412) if pinned => changed(),
        Some(404) => unavailable("AWS object or bucket unavailable"),
        _ => unavailable("AWS request failed. Check connectivity, endpoint and region"),
    }
}

// A forked child inherits the runtime of its parent without the threads that
// drive it. It can neither use nor drop such a runtime, because dropping would
// join those threads. Keep it and append one for the child.
struct Executor {
    process: u32,
    runtime: std::io::Result<Runtime>,
    child: OnceLock<Box<Executor>>,
}

impl Executor {
    fn current() -> Result<&'static Runtime> {
        static FIRST: OnceLock<Box<Executor>> = OnceLock::new();
        let process = std::process::id();
        let mut next = &FIRST;
        loop {
            let executor = next.get_or_init(|| {
                Box::new(Self {
                    process,
                    runtime: tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build(),
                    child: OnceLock::new(),
                })
            });
            if executor.process == process {
                return executor
                    .runtime
                    .as_ref()
                    .map_err(|_| unavailable("start AWS runtime"));
            }
            next = &executor.child;
        }
    }
}

// Keep the SDK executor alive for response streams. No identity, settings or
// credentials are shared here. All clients own their own SDK configuration.
pub(super) fn run<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    let rt = Executor::current()?;
    // Poll on the caller's blocking thread, including inside spawn_blocking.
    // The private runtime drives timers and I/O without nesting Tokio block_on.
    let _guard = rt.enter();
    futures_lite::future::block_on(future)
}

impl S3Client {
    /// Automatic credentials use the SDK chain. An explicit profile is the
    /// sole provider, including sources deliberately configured by that profile.
    pub fn new(options: AwsOptions) -> Result<Self> {
        Self::load(options, None)
    }

    /// Supply a refreshable provider instead of the ambient credential chain.
    pub fn with_provider(
        region: impl Into<String>,
        provider: impl ProvideCredentials + 'static,
    ) -> Result<Self> {
        Self::load(
            AwsOptions {
                profile: None,
                region: Some(region.into()),
            },
            Some(aws_credential_types::provider::SharedCredentialsProvider::new(provider)),
        )
    }

    fn load(
        options: AwsOptions,
        provider: Option<aws_credential_types::provider::SharedCredentialsProvider>,
    ) -> Result<Self> {
        run(async move {
            if options
                .profile
                .as_ref()
                .is_some_and(|p| p.trim().is_empty())
            {
                return Err(AwsError::Credentials.failure());
            }
            let region = match options.region {
                Some(name) => Region::new(name),
                None => {
                    let mut chain =
                        aws_config::default_provider::region::DefaultRegionChain::builder();
                    if let Some(name) = &options.profile {
                        chain = chain.profile_name(name);
                    }
                    chain
                        .build()
                        .region()
                        .await
                        .ok_or_else(|| AwsError::MissingRegion.failure())?
                }
            };
            if region.as_ref().trim().is_empty() {
                return Err(AwsError::MissingRegion.failure());
            }
            let mut loader = aws_config::defaults(BehaviorVersion::latest())
                .region(region.clone())
                .timeout_config(
                    aws_config::timeout::TimeoutConfig::builder()
                        .connect_timeout(Duration::from_secs(10))
                        .operation_timeout(Duration::from_secs(60))
                        .build(),
                );
            if let Some(profile) = options.profile {
                let base = loader
                    .profile_name(profile.clone())
                    .no_credentials()
                    .load()
                    .await;
                let mut config = aws_config::provider_config::ProviderConfig::default()
                    .with_region(Some(region));
                if let Some(retry) = base.retry_config() {
                    config = config.with_retry_config(retry.clone());
                }
                let credentials = aws_config::profile::ProfileFileCredentialsProvider::builder()
                    .configure(&config)
                    .profile_name(profile)
                    .build();
                let sdk = base
                    .to_builder()
                    .credentials_provider(
                        aws_credential_types::provider::SharedCredentialsProvider::new(credentials),
                    )
                    .build();
                return Self::from_config(&sdk);
            } else if let Some(provider) = provider {
                loader = loader.credentials_provider(provider);
            }
            Self::from_config(&loader.load().await)
        })
    }

    /// Use the caller's SDK settings and credential cache for both S3 and STS.
    pub fn from_config(config: &SdkConfig) -> Result<Self> {
        if config.region().is_none_or(|r| r.as_ref().trim().is_empty()) {
            return Err(AwsError::MissingRegion.failure());
        }
        if config.credentials_provider().is_none() {
            return Err(AwsError::Credentials.failure());
        }
        if config.behavior_version().is_none() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "provide an AWS SDK behavior version",
            ));
        }
        Ok(Self {
            s3: ProcessLocal::new(aws_sdk_s3::Client::new(config)),
            sts: Some(ProcessLocal::new(aws_sdk_sts::Client::new(config))),
        })
    }

    /// Use an existing S3 client. Account lookup requires a shared SDK config.
    pub fn from_client(s3: aws_sdk_s3::Client) -> Self {
        Self {
            s3: ProcessLocal::new(s3),
            sts: None,
        }
    }

    /// Look up the caller through STS. Setup also uses this operation to
    /// bind a plan to the caller. Ordinary archive access skips it.
    pub fn identity(&self) -> Result<super::Identity> {
        let sts = self.sts.as_ref().ok_or_else(|| {
            Error::new(
                ErrorKind::Unsupported,
                "identity lookup requires an STS client",
            )
        })?;
        let sts = sts.get()?;
        let result = run(async { sts.get_caller_identity().send().await.map_err(sdk_error) })?;
        Ok(super::Identity {
            account: result
                .account
                .ok_or_else(|| unavailable("missing caller account"))?,
            arn: result
                .arn
                .ok_or_else(|| unavailable("missing caller ARN"))?,
        })
    }
}
