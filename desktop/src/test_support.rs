use aws_credential_types::{
    Credentials,
    provider::{ProvideCredentials, future},
};
use gaga_app::s3::S3Client;

#[path = "../../tests/support/s3.rs"]
#[allow(dead_code)]
pub mod fixture;

#[path = "../../tests/support/upload.rs"]
#[allow(dead_code)]
pub mod upload_fixture;

#[derive(Debug)]
struct TestRole;

impl ProvideCredentials for TestRole {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::ready(Ok(Credentials::new(
            "TESTKEY",
            "fixtureOnlySecret",
            None,
            None,
            "test",
        )))
    }
}

fn client_at(url: String, region: &'static str) -> S3Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version_latest()
        .region(aws_sdk_s3::config::Region::new(region))
        .endpoint_url(url)
        .force_path_style(true)
        .credentials_provider(TestRole)
        .retry_config(aws_sdk_s3::config::retry::RetryConfig::standard().with_max_attempts(1))
        .build();
    S3Client::from_client(aws_sdk_s3::Client::from_conf(config))
}

pub fn client(origin: &fixture::Server) -> S3Client {
    client_at(origin.url(), "eu-west-1")
}

pub fn upload_client(origin: &upload_fixture::Server) -> S3Client {
    client_at(origin.url(), "us-west-2")
}

pub fn setup_client(origin: &fixture::Server, region: &'static str) -> S3Client {
    let config = aws_config::SdkConfig::builder()
        .behavior_version(aws_config::BehaviorVersion::latest())
        .endpoint_url(origin.url())
        .region(aws_config::Region::new(region))
        .credentials_provider(
            aws_credential_types::provider::SharedCredentialsProvider::new(TestRole),
        )
        .retry_config(aws_config::retry::RetryConfig::standard().with_max_attempts(1))
        .build();
    S3Client::from_config(&config).unwrap()
}
